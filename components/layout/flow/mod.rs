/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
#![allow(rustdoc::private_intra_doc_links)]

//! Flow layout, also known as block-and-inline layout.

use std::sync::Arc;

use app_units::{Au, MAX_AU};
use inline::InlineFormattingContext;
use layout_api::LayoutNode;
use malloc_size_of_derive::MallocSizeOf;
use rayon::iter::{IndexedParallelIterator, IntoParallelRefIterator, ParallelIterator};
use script::layout_dom::ServoLayoutNode;
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::color::ColorSpace;
use style::computed_values::caption_side::T as CaptionSide;
use style::computed_values::clear::T as StyleClear;
use style::computed_values::position::T as Position;
use style::context::SharedStyleContext;
use style::logical_geometry::Direction;
use style::properties::ComputedValues;
use style::servo::selector_parser::PseudoElement;
use style::values::computed::image::Image;
use style::values::computed::{BorderStyle, BreakBetween, BreakWithin};
use style::values::specified::align::AlignFlags;
use style::values::specified::{Display, TextAlignKeyword};

use crate::cell::ArcRefCell;
use crate::context::LayoutContext;
use crate::dom::WeakLayoutBox;
use crate::flow::float::{Clear, FloatBox, FloatSide, PlacementAmongFloats, SequentialLayoutState};
use crate::flow::same_formatting_context_block::SameFormattingContextBlock;
use crate::formatting_contexts::{Baselines, IndependentFormattingContext};
use crate::fragment_tree::{
    BaseFragmentInfo, BlockLevelLayoutInfo, BoxFragment, CollapsedBlockMargins, CollapsedMargin,
    Fragment, FragmentFlags, PositioningFragment, SpecificLayoutInfo, TextFragmentSource,
};
use crate::geom::{
    AuOrAuto, LogicalRect, LogicalSides, LogicalSides1D, LogicalVec2, PhysicalPoint, PhysicalRect,
    PhysicalSides, ToLogical, ToLogicalWithContainingBlock,
};
use crate::layout_box_base::{IndependentFormattingContextLayoutResult, LayoutBoxBase};
use crate::pages::{
    BlockBoundaryPlacement, BlockPageBuilder, ChildPageBreaks, InlineLine, InlineResumePoint,
    TableCellFragment, TableChildPlacement, TableChildPlacementOutcome,
    TableGroupUnsupportedReason, TableRow, TableRowGroup, TableRowGroupKind,
};
use crate::positioned::{AbsolutelyPositionedBox, PositioningContext, PositioningContextLength};
use crate::sizing::{
    self, ComputeInlineContentSizes, ContentSizes, InlineContentSizesResult, LazySize, Size,
    SizeConstraint, Sizes,
};
use crate::style_ext::{
    AspectRatio, ContentBoxSizesAndPBM, Display as LayoutDisplay, DisplayGeneratingBox,
    DisplayInside, DisplayLayoutInternal, LayoutStyle, PaddingBorderMargin,
};
use crate::{ConstraintSpace, ContainingBlock, ContainingBlockSize, IndefiniteContainingBlock};

mod construct;
pub mod float;
pub mod inline;
mod root;
mod same_formatting_context_block;

pub(crate) use construct::{BlockContainerBuilder, BlockLevelCreator};
pub(crate) use root::BoxTree;

#[derive(Debug, MallocSizeOf)]
pub(crate) struct BlockFormattingContext {
    pub contents: BlockContainer,
    pub contains_floats: bool,
}

#[derive(Debug, MallocSizeOf)]
pub(crate) enum BlockContainer {
    BlockLevelBoxes(Vec<ArcRefCell<BlockLevelBox>>),
    InlineFormattingContext(InlineFormattingContext),
}

impl BlockContainer {
    pub(crate) fn for_page(
        &self,
        context: &LayoutContext,
        page_index: usize,
        page_count: usize,
    ) -> Option<Self> {
        match self {
            Self::InlineFormattingContext(inline) => Some(Self::InlineFormattingContext(
                inline.for_page(context, page_index, page_count)?,
            )),
            Self::BlockLevelBoxes(boxes) => {
                let mut fresh = Vec::with_capacity(boxes.len());
                for child in boxes {
                    let child = child.borrow();
                    if child.with_base(|base| base.style.clone_position() != Position::Static) {
                        return None;
                    }
                    let child = match &*child {
                        BlockLevelBox::SameFormattingContextBlock(block)
                            if !block.contains_floats =>
                        {
                            BlockLevelBox::SameFormattingContextBlock(
                                SameFormattingContextBlock::new(
                                    block.base.fresh_for_page(),
                                    block.contents.for_page(context, page_index, page_count)?,
                                    false,
                                ),
                            )
                        },
                        BlockLevelBox::Independent(independent) => BlockLevelBox::Independent(
                            independent.for_page(context, page_index, page_count)?,
                        ),
                        _ => return None,
                    };
                    fresh.push(ArcRefCell::new(child));
                }
                Some(Self::BlockLevelBoxes(fresh))
            },
        }
    }

    fn contains_floats(&self) -> bool {
        match self {
            BlockContainer::BlockLevelBoxes(boxes) => boxes
                .iter()
                .any(|block_level_box| block_level_box.borrow().contains_floats()),
            BlockContainer::InlineFormattingContext(context) => context.contains_floats,
        }
    }

    pub(crate) fn repair_style(
        &mut self,
        context: &SharedStyleContext,
        node: &ServoLayoutNode,
        new_style: &ServoArc<ComputedValues>,
    ) {
        match self {
            BlockContainer::BlockLevelBoxes(..) => {},
            BlockContainer::InlineFormattingContext(inline_formatting_context) => {
                inline_formatting_context.repair_style(context, node, new_style)
            },
        }
    }

    pub(crate) fn subtree_size(&self) -> usize {
        match self {
            BlockContainer::BlockLevelBoxes(boxes) => boxes
                .iter()
                .map(|block_level_box| block_level_box.borrow().subtree_size())
                .sum(),
            BlockContainer::InlineFormattingContext(inline_formatting_context) => {
                inline_formatting_context.subtree_size()
            },
        }
    }
}

#[derive(Debug, MallocSizeOf)]
pub(crate) enum BlockLevelBox {
    Independent(IndependentFormattingContext),
    OutOfFlowAbsolutelyPositionedBox(ArcRefCell<AbsolutelyPositionedBox>),
    OutOfFlowFloatBox(FloatBox),
    OutsideMarker(OutsideMarker),
    SameFormattingContextBlock(SameFormattingContextBlock),
}

impl BlockLevelBox {
    pub(crate) fn repair_style(
        &mut self,
        context: &SharedStyleContext,
        node: &ServoLayoutNode,
        new_style: &ServoArc<ComputedValues>,
    ) {
        match self {
            BlockLevelBox::Independent(independent_formatting_context) => {
                independent_formatting_context.repair_style(context, node, new_style)
            },
            BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => positioned_box
                .borrow_mut()
                .context
                .repair_style(context, node, new_style),
            BlockLevelBox::OutOfFlowFloatBox(float_box) => {
                float_box.contents.repair_style(context, node, new_style)
            },
            BlockLevelBox::OutsideMarker(outside_marker) => {
                outside_marker.repair_style(context, node, new_style)
            },
            BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) => {
                same_formatting_context_block.repair_style(context, node, new_style)
            },
        }
    }

    pub(crate) fn with_base<T>(&self, callback: impl FnOnce(&LayoutBoxBase) -> T) -> T {
        match self {
            BlockLevelBox::Independent(independent_formatting_context) => {
                callback(&independent_formatting_context.base)
            },
            BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                callback(&positioned_box.borrow().context.base)
            },
            BlockLevelBox::OutOfFlowFloatBox(float_box) => callback(&float_box.contents.base),
            BlockLevelBox::OutsideMarker(outside_marker) => callback(&outside_marker.context.base),
            BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) => {
                callback(&same_formatting_context_block.base)
            },
        }
    }

    pub(crate) fn with_base_mut<T>(&mut self, callback: impl FnOnce(&mut LayoutBoxBase) -> T) -> T {
        match self {
            BlockLevelBox::Independent(independent_formatting_context) => {
                callback(&mut independent_formatting_context.base)
            },
            BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                callback(&mut positioned_box.borrow_mut().context.base)
            },
            BlockLevelBox::OutOfFlowFloatBox(float_box) => callback(&mut float_box.contents.base),
            BlockLevelBox::OutsideMarker(outside_marker) => {
                callback(&mut outside_marker.context.base)
            },
            BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) => {
                callback(&mut same_formatting_context_block.base)
            },
        }
    }

    pub(crate) fn attached_to_tree(&self, layout_box: WeakLayoutBox) {
        match self {
            Self::Independent(independent_formatting_context) => {
                independent_formatting_context.attached_to_tree(layout_box)
            },
            Self::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                positioned_box.borrow().context.attached_to_tree(layout_box)
            },
            Self::OutOfFlowFloatBox(float_box) => float_box.contents.attached_to_tree(layout_box),
            Self::OutsideMarker(outside_marker) => {
                outside_marker.context.attached_to_tree(layout_box)
            },
            Self::SameFormattingContextBlock(same_formatting_context_block) => {
                same_formatting_context_block
                    .contents
                    .attached_to_tree(layout_box)
            },
        }
    }

    fn contains_floats(&self) -> bool {
        match self {
            BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) => {
                same_formatting_context_block.contains_floats
            },
            BlockLevelBox::OutOfFlowFloatBox { .. } => true,
            _ => false,
        }
    }

    fn find_block_margin_collapsing_with_parent(
        &self,
        layout_context: &LayoutContext,
        collected_margin: &mut CollapsedMargin,
        containing_block: &ContainingBlock,
    ) -> bool {
        let layout_style = match self {
            BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) => {
                same_formatting_context_block.layout_style()
            },
            BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(_) |
            BlockLevelBox::OutOfFlowFloatBox(_) => return true,
            BlockLevelBox::OutsideMarker(_) => return false,
            BlockLevelBox::Independent(context) => {
                // FIXME: If the element doesn't fit next to floats, it will get clearance.
                // In that case this should be returning false.
                context.layout_style()
            },
        };

        // FIXME: This should only return false when 'clear' causes clearance.
        let style = layout_style.style();
        if style.get_box().clear != StyleClear::None {
            return false;
        }

        let ContentBoxSizesAndPBM {
            content_box_sizes,
            pbm,
            ..
        } = layout_style.content_box_sizes_and_padding_border_margin(&containing_block.into());
        let margin = pbm.margin.auto_is(Au::zero);
        collected_margin.adjoin_assign(&CollapsedMargin::new(margin.block_start));

        let BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) = self else {
            return false;
        };

        if !pbm.padding.block_start.is_zero() || !pbm.border.block_start.is_zero() {
            return false;
        }

        let available_inline_size =
            containing_block.size.inline - pbm.padding_border_sums.inline - margin.inline_sum();
        let available_block_size = containing_block.size.block.to_definite().map(|block_size| {
            Au::zero().max(block_size - pbm.padding_border_sums.block - margin.block_sum())
        });

        let tentative_block_size = content_box_sizes.block.resolve_extrinsic(
            Size::FitContent,
            Au::zero(),
            available_block_size,
        );

        let get_inline_content_sizes = || {
            let constraint_space = ConstraintSpace::new(
                tentative_block_size,
                style,
                None, /* TODO: support preferred aspect ratios on non-replaced boxes */
            );
            self.inline_content_sizes(layout_context, &constraint_space)
                .sizes
        };
        let inline_size = content_box_sizes.inline.resolve(
            Direction::Inline,
            Size::Stretch,
            Au::zero,
            Some(available_inline_size),
            get_inline_content_sizes,
            false, /* is_table */
        );

        let containing_block_for_children = ContainingBlock {
            size: ContainingBlockSize {
                inline: inline_size,
                block: tentative_block_size,
            },
            style,
        };

        if !same_formatting_context_block
            .contents
            .find_block_margin_collapsing_with_parent(
                layout_context,
                collected_margin,
                &containing_block_for_children,
            )
        {
            return false;
        }

        if !tentative_block_size.definite_or_min().is_zero() ||
            !pbm.padding_border_sums.block.is_zero()
        {
            return false;
        }

        collected_margin.adjoin_assign(&CollapsedMargin::new(margin.block_end));

        true
    }

    fn subtree_size(&self) -> usize {
        self.with_base(|base| base.subtree_size())
    }
}

#[derive(Clone, Copy, MallocSizeOf, PartialEq)]
pub(crate) struct CollapsibleWithParentStartMargin(bool);

/// The contentes of a BlockContainer created to render a list marker
/// for a list that has `list-style-position: outside`.
#[derive(Debug, MallocSizeOf)]
pub(crate) struct OutsideMarker {
    pub list_item_style: ServoArc<ComputedValues>,
    pub context: IndependentFormattingContext,
}

impl OutsideMarker {
    fn layout(
        &self,
        layout_context: &LayoutContext<'_>,
        containing_block: &ContainingBlock<'_>,
        positioning_context: &mut PositioningContext,
    ) -> Fragment {
        let style = &self.context.base.style;
        let preferred_aspect_ratio = self.context.preferred_aspect_ratio(&LogicalVec2::zero());
        let constraint_space =
            ConstraintSpace::new(SizeConstraint::default(), style, preferred_aspect_ratio);
        let content_sizes = self
            .context
            .inline_content_sizes(layout_context, &constraint_space);
        let containing_block_for_children = ContainingBlock {
            size: ContainingBlockSize {
                inline: content_sizes.sizes.max_content,
                block: SizeConstraint::default(),
            },
            style,
        };

        let layout = self.context.layout(
            layout_context,
            positioning_context,
            &containing_block_for_children,
            containing_block,
            preferred_aspect_ratio,
            &LazySize::intrinsic(),
        );

        let max_inline_size = layout
            .fragments
            .iter()
            .map(|fragment| {
                fragment
                    .base()
                    .map(|base| base.rect())
                    .unwrap_or_default()
                    .to_logical(&containing_block_for_children)
                    .max_inline_position()
            })
            .max()
            .unwrap_or_default();

        // Position the marker beyond the inline start of the border box list item. This needs to
        // take into account the border and padding of the item.
        //
        // TODO: This is the wrong containing block, as it should be the containing block of the
        // parent of this list item. What this means in practice is that the writing mode could be
        // wrong and padding defined as a percentage will be resolved incorrectly.
        //
        // TODO: This should use the LayoutStyle of the list item, not the default one. Currently
        // they are the same, but this could change in the future.
        let pbm_of_list_item =
            LayoutStyle::Default(&self.list_item_style).padding_border_margin(containing_block);
        let content_rect = LogicalRect {
            start_corner: LogicalVec2 {
                inline: -max_inline_size -
                    (pbm_of_list_item.border.inline_start +
                        pbm_of_list_item.padding.inline_start),
                block: Zero::zero(),
            },
            size: LogicalVec2 {
                inline: max_inline_size,
                block: layout.content_block_size,
            },
        };

        let mut base_fragment_info = BaseFragmentInfo::anonymous();
        base_fragment_info.flags |= FragmentFlags::IS_OUTSIDE_LIST_ITEM_MARKER;

        Fragment::Box(
            BoxFragment::new(
                base_fragment_info,
                style.clone(),
                layout.fragments,
                content_rect.as_physical(Some(containing_block)),
                PhysicalSides::zero(),
                PhysicalSides::zero(),
                PhysicalSides::zero(),
                layout.specific_layout_info,
            )
            .into(),
        )
    }

    fn repair_style(
        &mut self,
        context: &SharedStyleContext,
        node: &ServoLayoutNode,
        new_style: &ServoArc<ComputedValues>,
    ) {
        self.list_item_style = node.parent_style(context);
        self.context.repair_style(context, node, new_style);
    }
}

impl BlockFormattingContext {
    pub(super) fn layout(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
    ) -> IndependentFormattingContextLayoutResult {
        let mut sequential_layout_state =
            if self.contains_floats || !layout_context.allow_parallel_layout {
                Some(SequentialLayoutState::new(containing_block.size.inline))
            } else {
                None
            };

        // Since this is an independent formatting context, we don't ignore block margins when
        // resolving a stretch block size of the children.
        // https://drafts.csswg.org/css-sizing-4/#stretch-fit-sizing
        let ignore_block_margins_for_stretch = LogicalSides1D::new(false, false);

        let flow_layout = self.contents.layout(
            layout_context,
            positioning_context,
            containing_block,
            sequential_layout_state.as_mut(),
            CollapsibleWithParentStartMargin(false),
            ignore_block_margins_for_stretch,
        );
        debug_assert!(
            !flow_layout
                .collapsible_margins_in_children
                .collapsed_through
        );

        // The content height of a BFC root should include any float participating in that BFC
        // (https://drafts.csswg.org/css2/#root-height), we implement this by imagining there is
        // an element with `clear: both` after the actual contents.
        let clearance = sequential_layout_state.and_then(|sequential_layout_state| {
            sequential_layout_state.calculate_clearance(Clear::Both, &CollapsedMargin::zero())
        });

        IndependentFormattingContextLayoutResult {
            fragments: flow_layout.fragments,
            content_block_size: flow_layout.content_block_size +
                flow_layout.collapsible_margins_in_children.end.solve() +
                clearance.unwrap_or_default(),
            content_inline_size_for_table: None,
            baselines: flow_layout.baselines,
            depends_on_block_constraints: flow_layout.depends_on_block_constraints,
            specific_layout_info: None,
            collapsible_margins_in_children: CollapsedBlockMargins::zero(),
        }
    }

    #[inline]
    pub(crate) fn layout_style<'a>(&self, base: &'a LayoutBoxBase) -> LayoutStyle<'a> {
        LayoutStyle::Default(&base.style)
    }

    pub(crate) fn repair_style(
        &mut self,
        context: &SharedStyleContext,
        node: &ServoLayoutNode,
        new_style: &ServoArc<ComputedValues>,
    ) {
        self.contents.repair_style(context, node, new_style);
    }

    pub(crate) fn attached_to_tree(&self, layout_box: WeakLayoutBox) {
        self.contents.attached_to_tree(layout_box);
    }
}

/// Finds the min/max-content inline size of the block-level children of a block container.
/// The in-flow boxes will stack vertically, so we only need to consider the maximum size.
/// But floats can flow horizontally depending on 'clear', so we may need to sum their sizes.
/// CSS 2 does not define the exact algorithm, this logic is based on the behavior observed
/// on Gecko and Blink.
fn compute_inline_content_sizes_for_block_level_boxes(
    boxes: &[ArcRefCell<BlockLevelBox>],
    layout_context: &LayoutContext,
    containing_block: &IndefiniteContainingBlock,
) -> InlineContentSizesResult {
    let get_box_info = |box_: &ArcRefCell<BlockLevelBox>| {
        match &*box_.borrow() {
            BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(_) |
            BlockLevelBox::OutsideMarker { .. } => None,
            BlockLevelBox::OutOfFlowFloatBox(float_box) => {
                let inline_content_sizes_result = float_box.contents.outer_inline_content_sizes(
                    layout_context,
                    containing_block,
                    &LogicalVec2::zero(),
                    false, /* auto_block_size_stretches_to_containing_block */
                );
                let style = &float_box.contents.style();
                let container_writing_mode = containing_block.style.writing_mode;
                Some((
                    inline_content_sizes_result,
                    FloatSide::from_style_and_container_writing_mode(style, container_writing_mode),
                    Clear::from_style_and_container_writing_mode(style, container_writing_mode),
                ))
            },
            BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) => {
                let base = &same_formatting_context_block.base;
                let contents = &same_formatting_context_block.contents;
                let is_anonymous_block =
                    matches!(base.style.pseudo(), Some(PseudoElement::ServoAnonymousBox));
                let inline_content_sizes_result = sizing::outer_inline(
                    base,
                    &contents.layout_style(base),
                    containing_block,
                    &LogicalVec2::zero(),
                    false,               /* auto_block_size_stretches_to_containing_block */
                    false,               /* is_replaced */
                    !is_anonymous_block, /* establishes_containing_block */
                    |_| None, /* TODO: support preferred aspect ratios on non-replaced boxes */
                    |constraint_space| {
                        base.inline_content_sizes(layout_context, constraint_space, contents)
                    },
                    |_aspect_ratio| None,
                );
                // A block in the same BFC can overlap floats, it's not moved next to them,
                // so we shouldn't add its size to the size of the floats.
                // Instead, we treat it like an independent block with 'clear: both',
                // except if it's an anonymous block.
                // Presumably, the exception is because an anonymous block will always have
                // inline-level contents, which don't overlap floats. However, the same might
                // also happen with a non-anonymous block, so the logic is a bit arbitrary,
                // but matches other browsers (see #41280).
                let clear = if is_anonymous_block {
                    Clear::None
                } else {
                    Clear::Both
                };
                Some((inline_content_sizes_result, None, clear))
            },
            BlockLevelBox::Independent(independent) => {
                let inline_content_sizes_result = independent.outer_inline_content_sizes(
                    layout_context,
                    containing_block,
                    &LogicalVec2::zero(),
                    false, /* auto_block_size_stretches_to_containing_block */
                );
                Some((
                    inline_content_sizes_result,
                    None,
                    Clear::from_style_and_container_writing_mode(
                        independent.style(),
                        containing_block.style.writing_mode,
                    ),
                ))
            },
        }
    };

    /// When iterating the block-level boxes to compute the inline content sizes,
    /// this struct contains the data accumulated up to the current box.
    #[derive(Default)]
    struct AccumulatedData {
        /// Whether the inline size depends on the block one.
        depends_on_block_constraints: bool,
        /// The maximum size seen so far, not including trailing uncleared floats.
        max_size: ContentSizes,
        /// The size of the trailing uncleared floats on the inline-start and
        /// inline-end sides of the containing block.
        floats: LogicalSides1D<ContentSizes>,
    }

    impl AccumulatedData {
        fn max_size_including_uncleared_floats(&self) -> ContentSizes {
            self.max_size.max(self.floats.start.union(&self.floats.end))
        }
        fn clear_floats(&mut self, clear: Clear) {
            match clear {
                Clear::InlineStart => {
                    self.max_size = self.max_size_including_uncleared_floats();
                    self.floats.start = ContentSizes::default();
                },
                Clear::InlineEnd => {
                    self.max_size = self.max_size_including_uncleared_floats();
                    self.floats.end = ContentSizes::default();
                },
                Clear::Both => {
                    self.max_size = self.max_size_including_uncleared_floats();
                    self.floats = LogicalSides1D::default();
                },
                Clear::None => {},
            };
        }
    }

    let accumulate =
        |mut data: AccumulatedData,
         (inline_content_sizes_result, float, clear): (InlineContentSizesResult, _, _)| {
            let size = inline_content_sizes_result.sizes.max(ContentSizes::zero());
            let depends_on_block_constraints =
                inline_content_sizes_result.depends_on_block_constraints;
            data.depends_on_block_constraints |= depends_on_block_constraints;
            data.clear_floats(clear);
            match float {
                Some(FloatSide::InlineStart) => data.floats.start.union_assign(&size),
                Some(FloatSide::InlineEnd) => data.floats.end.union_assign(&size),
                None => {
                    data.max_size
                        .max_assign(data.floats.start.union(&data.floats.end).union(&size));
                    data.floats = LogicalSides1D::default();
                },
            }
            data
        };

    let job_counts = boxes
        .iter()
        .map(|block_level_box| block_level_box.borrow().subtree_size());
    let data = if layout_context.should_parallelize_layout(job_counts) {
        boxes
            .par_iter()
            .filter_map(get_box_info)
            .collect::<Vec<_>>()
            .into_iter()
            .fold(AccumulatedData::default(), accumulate)
    } else {
        boxes
            .iter()
            .filter_map(get_box_info)
            .fold(AccumulatedData::default(), accumulate)
    };
    InlineContentSizesResult {
        depends_on_block_constraints: data.depends_on_block_constraints,
        sizes: data.max_size_including_uncleared_floats(),
    }
}

impl BlockContainer {
    fn layout(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
        sequential_layout_state: Option<&mut SequentialLayoutState>,
        collapsible_with_parent_start_margin: CollapsibleWithParentStartMargin,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
    ) -> IndependentFormattingContextLayoutResult {
        match self {
            BlockContainer::BlockLevelBoxes(child_boxes) => layout_block_level_children(
                layout_context,
                positioning_context,
                child_boxes,
                containing_block,
                sequential_layout_state,
                collapsible_with_parent_start_margin,
                ignore_block_margins_for_stretch,
            ),
            BlockContainer::InlineFormattingContext(ifc) => ifc.layout(
                layout_context,
                positioning_context,
                containing_block,
                sequential_layout_state,
                collapsible_with_parent_start_margin,
            ),
        }
    }

    #[inline]
    pub(crate) fn layout_style<'a>(&self, base: &'a LayoutBoxBase) -> LayoutStyle<'a> {
        LayoutStyle::Default(&base.style)
    }

    pub(crate) fn attached_to_tree(&self, layout_box: WeakLayoutBox) {
        match self {
            Self::BlockLevelBoxes(child_boxes) => {
                for child_box in child_boxes {
                    child_box.borrow_mut().with_base_mut(|base| {
                        base.parent_box.replace(layout_box.clone());
                    });
                }
            },
            Self::InlineFormattingContext(ifc) => ifc.attached_to_tree(layout_box),
        }
    }

    fn find_block_margin_collapsing_with_parent(
        &self,
        layout_context: &LayoutContext,
        collected_margin: &mut CollapsedMargin,
        containing_block_for_children: &ContainingBlock,
    ) -> bool {
        match self {
            BlockContainer::BlockLevelBoxes(boxes) => boxes.iter().all(|block_level_box| {
                block_level_box
                    .borrow()
                    .find_block_margin_collapsing_with_parent(
                        layout_context,
                        collected_margin,
                        containing_block_for_children,
                    )
            }),
            BlockContainer::InlineFormattingContext(context) => context
                .find_block_margin_collapsing_with_parent(
                    layout_context,
                    collected_margin,
                    containing_block_for_children,
                ),
        }
    }
}

impl ComputeInlineContentSizes for BlockContainer {
    fn compute_inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        match &self {
            Self::BlockLevelBoxes(boxes) => compute_inline_content_sizes_for_block_level_boxes(
                boxes,
                layout_context,
                &constraint_space.into(),
            ),
            Self::InlineFormattingContext(context) => {
                context.compute_inline_content_sizes(layout_context, constraint_space)
            },
        }
    }
}

fn layout_block_level_children(
    layout_context: &LayoutContext,
    positioning_context: &mut PositioningContext,
    child_boxes: &[ArcRefCell<BlockLevelBox>],
    containing_block: &ContainingBlock,
    mut sequential_layout_state: Option<&mut SequentialLayoutState>,
    collapsible_with_parent_start_margin: CollapsibleWithParentStartMargin,
    ignore_block_margins_for_stretch: LogicalSides1D<bool>,
) -> IndependentFormattingContextLayoutResult {
    let mut placement_state =
        PlacementState::new(collapsible_with_parent_start_margin, containing_block);
    // Fixed children do not participate in normal flow. In particular, adding
    // a page footer must neither consume the pagination claim of a single
    // wrapper nor disable pagination of its in-flow siblings. Their placeholder
    // still receives its ordinary static position below; page placement does
    // not assign it a contribution or honor its break properties.
    let mut flow_child_count = 0;
    let mut supports_simple_block_pagination = true;
    let mut supports_single_fragmentable_child = false;
    for child_box in child_boxes {
        let child = child_box.borrow();
        if is_fixed_positioned_child(&child) {
            continue;
        }
        flow_child_count += 1;
        supports_simple_block_pagination &= is_simple_normal_flow_child(&child);
        supports_single_fragmentable_child = match &*child {
            BlockLevelBox::SameFormattingContextBlock(block) => {
                matches!(&block.contents, BlockContainer::InlineFormattingContext(_))
            },
            BlockLevelBox::Independent(context) => context.is_table(),
            _ => false,
        };
    }
    supports_single_fragmentable_child &= flow_child_count == 1;
    let mut page_builder = layout_context.block_pagination.claim(
        flow_child_count,
        supports_simple_block_pagination,
        supports_single_fragmentable_child,
    );

    let fragments = match sequential_layout_state {
        Some(ref mut sequential_layout_state) => layout_block_level_children_sequentially(
            layout_context,
            positioning_context,
            child_boxes,
            sequential_layout_state,
            &mut placement_state,
            ignore_block_margins_for_stretch,
            page_builder.as_mut(),
        ),
        None => layout_block_level_children_in_parallel(
            layout_context,
            positioning_context,
            child_boxes,
            &mut placement_state,
            ignore_block_margins_for_stretch,
            page_builder.as_mut(),
        ),
    };

    if let Some(page_builder) = page_builder {
        layout_context
            .block_pagination
            .complete(page_builder.finish());
    }

    let depends_on_block_constraints = fragments.iter().any(|fragment| {
        fragment.base().is_some_and(|base| {
            base.flags.contains(
                FragmentFlags::SIZE_DEPENDS_ON_BLOCK_CONSTRAINTS_AND_CAN_BE_CHILD_OF_FLEX_ITEM,
            )
        })
    });

    let (content_block_size, collapsible_margins_in_children, baselines) = placement_state.finish();
    IndependentFormattingContextLayoutResult {
        fragments,
        content_block_size,
        collapsible_margins_in_children,
        baselines,
        depends_on_block_constraints,
        content_inline_size_for_table: None,
        specific_layout_info: None,
    }
}

fn is_simple_normal_flow_child(child: &BlockLevelBox) -> bool {
    matches!(
        child,
        BlockLevelBox::Independent(_) | BlockLevelBox::SameFormattingContextBlock(_)
    ) && !child.contains_floats()
}

fn is_fixed_positioned_child(child: &BlockLevelBox) -> bool {
    matches!(child, BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(_)) &&
        child.with_base(|base| base.style.clone_position() == Position::Fixed)
}

fn layout_block_level_children_in_parallel(
    layout_context: &LayoutContext,
    positioning_context: &mut PositioningContext,
    child_boxes: &[ArcRefCell<BlockLevelBox>],
    placement_state: &mut PlacementState,
    ignore_block_margins_for_stretch: LogicalSides1D<bool>,
    mut page_builder: Option<&mut BlockPageBuilder>,
) -> Vec<Fragment> {
    let mut layout_results: Vec<(Fragment, PositioningContext)> =
        Vec::with_capacity(child_boxes.len());

    child_boxes
        .par_iter()
        .map(|child_box| {
            let mut child_positioning_context = PositioningContext::default();
            let fragment = child_box.borrow().layout(
                layout_context,
                &mut child_positioning_context,
                placement_state.containing_block,
                /* sequential_layout_state = */ None,
                /* collapsible_with_parent_start_margin = */ None,
                ignore_block_margins_for_stretch,
                false, /* has_inline_parent */
            );
            (fragment, child_positioning_context)
        })
        .collect_into_vec(&mut layout_results);

    let mut fragments = Vec::with_capacity(layout_results.len());
    for (child_index, (mut fragment, mut child_positioning_context)) in
        layout_results.into_iter().enumerate()
    {
        prepare_fragmentainer_boundary(
            page_builder.as_deref_mut(),
            child_index,
            &child_boxes[child_index].borrow(),
            &fragment,
            placement_state,
        );
        placement_state.place_fragment_and_update_baseline(&mut fragment, None);
        child_positioning_context.adjust_static_position_of_hoisted_fragments(
            &fragment,
            PositioningContextLength::zero(),
        );
        positioning_context.append(child_positioning_context);
        fragments.push(fragment);
    }
    fragments
}

fn layout_block_level_children_sequentially(
    layout_context: &LayoutContext,
    positioning_context: &mut PositioningContext,
    child_boxes: &[ArcRefCell<BlockLevelBox>],
    sequential_layout_state: &mut SequentialLayoutState,
    placement_state: &mut PlacementState,
    ignore_block_margins_for_stretch: LogicalSides1D<bool>,
    mut page_builder: Option<&mut BlockPageBuilder>,
) -> Vec<Fragment> {
    // Because floats are involved, we do layout for this block formatting context in tree
    // order without parallelism. This enables mutable access to a `SequentialLayoutState` that
    // tracks every float encountered so far (again in tree order).
    let mut fragments = Vec::with_capacity(child_boxes.len());
    for (child_index, child_box) in child_boxes.iter().enumerate() {
        fragments.push(layout_block_level_child(
            layout_context,
            positioning_context,
            &child_box.borrow(),
            Some(sequential_layout_state),
            placement_state,
            ignore_block_margins_for_stretch,
            false, /* has_inline_parent */
            page_builder.as_deref_mut(),
            child_index,
        ));
    }
    fragments
}

#[allow(clippy::too_many_arguments)]
fn layout_block_level_child(
    layout_context: &LayoutContext,
    positioning_context: &mut PositioningContext,
    child_box: &BlockLevelBox,
    mut sequential_layout_state: Option<&mut SequentialLayoutState>,
    placement_state: &mut PlacementState,
    ignore_block_margins_for_stretch: LogicalSides1D<bool>,
    has_inline_parent: bool,
    page_builder: Option<&mut BlockPageBuilder>,
    child_index: usize,
) -> Fragment {
    let positioning_context_length_before_layout = positioning_context.len();
    let mut fragment = child_box.layout(
        layout_context,
        positioning_context,
        placement_state.containing_block,
        sequential_layout_state.as_deref_mut(),
        Some(CollapsibleWithParentStartMargin(
            placement_state.next_in_flow_margin_collapses_with_parent_start_margin,
        )),
        ignore_block_margins_for_stretch,
        has_inline_parent,
    );

    prepare_fragmentainer_boundary(
        page_builder,
        child_index,
        child_box,
        &fragment,
        placement_state,
    );
    placement_state.place_fragment_and_update_baseline(&mut fragment, sequential_layout_state);
    positioning_context.adjust_static_position_of_hoisted_fragments(
        &fragment,
        positioning_context_length_before_layout,
    );

    fragment
}

fn prepare_fragmentainer_boundary(
    page_builder: Option<&mut BlockPageBuilder>,
    child_index: usize,
    child_box: &BlockLevelBox,
    fragment: &Fragment,
    placement_state: &mut PlacementState,
) {
    let Some(page_builder) = page_builder else {
        return;
    };
    if is_fixed_positioned_child(child_box) {
        debug_assert!(matches!(
            fragment,
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_)
        ));
        page_builder.skip_out_of_flow_child(child_index);
        return;
    }
    let metrics = placement_state
        .block_boundary_metrics(fragment)
        .expect("simple normal-flow children must produce block fragments");
    let node = child_box.with_base(|base| {
        base.base_fragment_info
            .tag
            .map(|tag| tag.to_display_list_fragment_id())
    });
    let breaks = child_box.with_base(|base| {
        let box_style = base.style.get_box();
        ChildPageBreaks {
            before: forces_page_break(box_style.break_before),
            after: forces_page_break(box_style.break_after),
            inside_avoid: matches!(
                box_style.break_inside,
                BreakWithin::Avoid | BreakWithin::AvoidPage
            ),
        }
    });
    set_table_border_capture_suppressed(fragment, false);
    let retained_table = match retained_table_rows(fragment, placement_state) {
        Ok(table) => table,
        Err(reason) => {
            page_builder.warn_unsupported_table_group_pagination(child_index, node, reason);
            set_table_border_capture_suppressed(fragment, true);
            None
        },
    };
    let has_table_captions = retained_table.as_ref().map_or_else(
        || table_has_captions(fragment),
        |table| table.has_captions(),
    );
    if let Some(table) = retained_table.as_ref() {
        if !table.bordered_rows_fit(page_builder.available_block_size()) {
            page_builder.warn_unsupported_table_group_pagination(
                child_index,
                node,
                TableGroupUnsupportedReason::UnsupportedLayout,
            );
            set_table_border_capture_suppressed(fragment, true);
        } else {
            match page_builder.place_table_child(
                child_index,
                node,
                placement_state.current_block_direction_position,
                metrics.fresh_page_contribution,
                &table.rows,
                &table.groups,
                &table.cell_fragments,
                breaks,
            ) {
                TableChildPlacementOutcome::Placed(placement) => {
                    // A continued headerless grid needs a new top border on each
                    // page. Until that ownership is represented, keep its capture
                    // fail-closed while allowing an intact table (including one
                    // shifted as a whole onto the next page).
                    if table.has_borders &&
                        !table
                            .groups
                            .iter()
                            .any(|group| group.kind == TableRowGroupKind::Header) &&
                        placement
                            .row_translations
                            .windows(2)
                            .any(|pair| pair[0] != pair[1])
                    {
                        page_builder.warn_unsupported_table_group_pagination(
                            child_index,
                            node,
                            TableGroupUnsupportedReason::CollapsedBorders,
                        );
                        set_table_border_capture_suppressed(fragment, true);
                    }
                    table.apply(
                        placement,
                        placement_state.containing_block.style.writing_mode,
                    );
                    return;
                },
                TableChildPlacementOutcome::WholeChild => {},
                TableChildPlacementOutcome::Unsupported => {
                    set_table_border_capture_suppressed(fragment, true);
                },
            }
        }
    }
    if has_table_captions {
        page_builder.warn_unsupported_table_caption_pagination(child_index, node);
    }
    if let Some((lines, line_fragments, box_fragment)) =
        retained_inline_lines(fragment, placement_state) &&
        let Some(placement) = page_builder.place_inline_child(
            child_index,
            node,
            placement_state.current_block_direction_position,
            &lines,
            breaks,
        )
    {
        let writing_mode = placement_state.containing_block.style.writing_mode;
        for (line, translation) in line_fragments.iter().zip(&placement.line_translations) {
            if translation.is_zero() {
                continue;
            }
            line.base.translate_rect(
                LogicalVec2 {
                    inline: Au::zero(),
                    block: *translation,
                }
                .to_physical_size(writing_mode),
            );
            line.clear_scrollable_overflow();
        }
        if !placement.added_block_size.is_zero() {
            let mut content_rect = box_fragment
                .content_rect()
                .to_logical(placement_state.containing_block);
            content_rect.size.block += placement.added_block_size;
            box_fragment
                .base
                .set_rect(content_rect.as_physical(Some(placement_state.containing_block)));
            box_fragment.clear_scrollable_overflow();
        }
        return;
    }
    if let BlockBoundaryPlacement::NewPage { block_origin } = page_builder.place_child(
        child_index,
        node,
        placement_state.current_block_direction_position,
        metrics.current_page_contribution,
        metrics.fresh_page_contribution,
        breaks,
    ) {
        placement_state.start_new_fragmentainer(block_origin);
    }
}

fn forces_page_break(value: BreakBetween) -> bool {
    matches!(value, BreakBetween::Always | BreakBetween::Page)
}

fn set_table_border_capture_suppressed(fragment: &Fragment, suppressed: bool) {
    let visit_box = |fragment: &BoxFragment| {
        let is_cell = matches!(
            LayoutDisplay::from(fragment.style().get_box().display),
            LayoutDisplay::GeneratingBox(DisplayGeneratingBox::LayoutInternal(
                DisplayLayoutInternal::TableCell
            ))
        );
        if is_cell || fragment.is_table_grid() || fragment.is_table_grid_with_collapsed_borders() {
            fragment.set_table_border_capture_suppressed(suppressed);
        }
    };
    match fragment {
        Fragment::LayoutRoot(root) => {
            let root = root.inner_box_fragment();
            visit_box(&root);
            for child in &root.children {
                set_table_border_capture_suppressed(child, suppressed);
            }
        },
        Fragment::Box(fragment) | Fragment::Float(fragment) => {
            visit_box(fragment);
            for child in &fragment.children {
                set_table_border_capture_suppressed(child, suppressed);
            }
        },
        Fragment::Positioning(fragment) => {
            for child in &fragment.children {
                set_table_border_capture_suppressed(child, suppressed);
            }
        },
        Fragment::AbsoluteOrFixedPositionedPlaceholder(_) |
        Fragment::Text(_) |
        Fragment::Image(_) |
        Fragment::IFrame(_) => {},
    }
}

fn fragment_page_breaks(fragment: &BoxFragment) -> ChildPageBreaks {
    let style = fragment.style();
    let box_style = style.get_box();
    ChildPageBreaks {
        before: forces_page_break(box_style.break_before),
        after: forces_page_break(box_style.break_after),
        inside_avoid: matches!(
            box_style.break_inside,
            BreakWithin::Avoid | BreakWithin::AvoidPage
        ),
    }
}

struct RetainedTableFragments<'a> {
    rows: Vec<TableRow>,
    row_fragments: Vec<&'a BoxFragment>,
    row_cells: Vec<Vec<RetainedTableCell<'a>>>,
    cell_fragments: Vec<TableCellFragment>,
    retained_cell_fragments: Vec<RetainedTableCellFragment<'a>>,
    split_containers: Vec<&'a BoxFragment>,
    groups: Vec<TableRowGroup>,
    group_fragments: Vec<&'a BoxFragment>,
    bottom_captions: Vec<&'a BoxFragment>,
    grid: &'a BoxFragment,
    wrapper: &'a BoxFragment,
    has_borders: bool,
}

struct RetainedTableCell<'a> {
    fragment: &'a BoxFragment,
    alignment: &'a PositioningFragment,
}

struct RetainedTableCellFragment<'a> {
    fragment: &'a Fragment,
    split_container_index: Option<usize>,
}

impl RetainedTableFragments<'_> {
    fn has_captions(&self) -> bool {
        self.wrapper.children.len() > 1
    }

    fn bordered_rows_fit(&self, available_block_size: Au) -> bool {
        if !self.has_borders {
            return true;
        }
        let header = self
            .groups
            .iter()
            .find(|group| group.kind == TableRowGroupKind::Header);
        let body_capacity =
            available_block_size - header.map_or(Au::zero(), |group| group.block_size);
        header.is_none_or(|group| {
            group.block_size > Au::zero() && group.block_size < available_block_size
        }) && body_capacity > Au::zero() &&
            self.rows.iter().enumerate().all(|(position, row)| {
                row.block_size > Au::zero() &&
                    row.block_size <=
                        if header.is_some_and(|group| {
                            position >= group.first_row_index && position < group.end_row_index
                        }) {
                            available_block_size
                        } else {
                            body_capacity
                        }
            })
    }

    fn apply(&self, placement: TableChildPlacement, writing_mode: crate::WritingMode) {
        for (retained, translation) in self
            .retained_cell_fragments
            .iter()
            .zip(&placement.cell_fragment_translations)
        {
            if !translation.is_zero() {
                let base = retained
                    .fragment
                    .base()
                    .expect("retained cell fragments have geometry");
                base.translate_rect(
                    LogicalVec2 {
                        inline: Au::zero(),
                        block: *translation,
                    }
                    .to_physical_size(writing_mode),
                );
                retained.fragment.clear_scrollable_overflow();
            }
        }

        let mut split_container_extensions = vec![Au::zero(); self.split_containers.len()];
        for (retained, translation) in self
            .retained_cell_fragments
            .iter()
            .zip(&placement.cell_fragment_translations)
        {
            if let Some(index) = retained.split_container_index {
                split_container_extensions[index] =
                    split_container_extensions[index].max(*translation);
            }
        }
        for (container, extension) in self.split_containers.iter().zip(split_container_extensions) {
            grow_horizontal_box(container, extension);
        }

        for (row_index, ((row, translation), extension)) in self
            .row_fragments
            .iter()
            .zip(&placement.row_translations)
            .zip(&placement.row_block_extensions)
            .enumerate()
        {
            if !translation.is_zero() {
                row.base.translate_rect(
                    LogicalVec2 {
                        inline: Au::zero(),
                        block: *translation,
                    }
                    .to_physical_size(writing_mode),
                );
                row.clear_scrollable_overflow();
            }
            grow_horizontal_box(row, *extension);
            for cell in &self.row_cells[row_index] {
                grow_horizontal_box(cell.fragment, *extension);
                grow_horizontal_positioning(cell.alignment, *extension);
            }
        }

        // Top captions keep their first-fragment position; bottom captions follow the last row.
        for caption in &self.bottom_captions {
            if placement.added_block_size.is_zero() {
                break;
            }
            caption.base.translate_rect(
                LogicalVec2 {
                    inline: Au::zero(),
                    block: placement.added_block_size,
                }
                .to_physical_size(writing_mode),
            );
            caption.clear_scrollable_overflow();
        }

        for (group, fragment) in self.groups.iter().zip(&self.group_fragments) {
            let added = self
                .rows
                .iter()
                .zip(
                    placement
                        .row_translations
                        .iter()
                        .zip(&placement.row_block_extensions),
                )
                .filter_map(|(row, (translation, extension))| {
                    (row.row_group_index == Some(group.row_group_index))
                        .then_some(*translation + *extension)
                })
                .max()
                .unwrap_or_default();
            grow_horizontal_box(fragment, added);
        }
        grow_horizontal_box(self.grid, placement.added_block_size);
        grow_horizontal_box(self.wrapper, placement.added_block_size);
    }
}

fn grow_horizontal_box(fragment: &BoxFragment, added_block_size: Au) {
    if added_block_size.is_zero() {
        return;
    }
    let mut rect = fragment.base.rect();
    rect.size.height += added_block_size;
    fragment.base.set_rect(rect);
    fragment.clear_scrollable_overflow();
}

fn grow_horizontal_positioning(fragment: &PositioningFragment, added_block_size: Au) {
    if added_block_size.is_zero() {
        return;
    }
    let mut rect = fragment.base.rect();
    rect.size.height += added_block_size;
    fragment.base.set_rect(rect);
    fragment.clear_scrollable_overflow();
}

fn retained_table_rows<'a>(
    fragment: &'a Fragment,
    placement_state: &PlacementState,
) -> Result<Option<RetainedTableFragments<'a>>, TableGroupUnsupportedReason> {
    let Fragment::Box(wrapper) = fragment else {
        return Ok(None);
    };
    if !wrapper.is_table_wrapper() {
        return Ok(None);
    }
    let wrapper_writing_mode = wrapper.style().writing_mode;
    if !placement_state
        .containing_block
        .style
        .writing_mode
        .is_horizontal() ||
        !wrapper_writing_mode.is_horizontal() ||
        !wrapper_writing_mode.is_bidi_ltr()
    {
        return Err(TableGroupUnsupportedReason::UnsupportedLayout);
    }

    let mut grid = None;
    let mut collapsed_grid = false;
    let mut has_borders = false;
    let mut bottom_captions = Vec::new();
    for child in &wrapper.children {
        let Fragment::Box(child) = child else {
            return Err(TableGroupUnsupportedReason::UnsupportedLayout);
        };
        if child.is_table_grid_with_collapsed_borders() {
            let layout_info = child.specific_layout_info();
            let Some(SpecificLayoutInfo::TableGridWithCollapsedBorders(table_info)) =
                layout_info.as_deref()
            else {
                unreachable!();
            };
            let no_visible_borders = table_info.has_no_visible_borders();
            if !no_visible_borders &&
                table_info.uniform_solid_visible_border().is_none() &&
                !table_info.has_solid_horizontal_borders()
            {
                return Err(TableGroupUnsupportedReason::CollapsedBorders);
            }
            collapsed_grid = true;
            has_borders |= !no_visible_borders;
        } else if child.is_table_grid() {
            has_borders |= separate_table_border_profile(child)
                .ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;
        }
        if child.is_table_grid() || child.is_table_grid_with_collapsed_borders() {
            if grid.replace(child.as_ref()).is_some() {
                return Err(TableGroupUnsupportedReason::UnsupportedLayout);
            }
            continue;
        }
        match child.style().clone_caption_side() {
            CaptionSide::Top if grid.is_none() => {},
            CaptionSide::Bottom if grid.is_some() => bottom_captions.push(child.as_ref()),
            _ => return Err(TableGroupUnsupportedReason::UnsupportedLayout),
        }
    }
    let grid = grid.ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;

    let wrapper_block_start = placement_state
        .unplaced_content_block_start(wrapper)
        .ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;
    let grid_block_start = wrapper_block_start + grid.base.rect().origin.y;
    let mut rows = Vec::new();
    let mut row_fragments = Vec::new();
    let mut row_cells = Vec::new();
    let mut cell_fragments = Vec::new();
    let mut retained_cell_fragments = Vec::new();
    let mut split_containers = Vec::new();
    let mut groups = Vec::new();
    let mut group_fragments = Vec::new();

    for child in &grid.children {
        // Explicit columns retain non-painting geometry before the row fragments.
        // Their backgrounds are already retained on the owning cells, so these
        // empty track markers do not participate in row pagination.
        if let Fragment::Positioning(track) = child &&
            !track.is_line_box() &&
            track.children.is_empty() &&
            matches!(
                LayoutDisplay::from(track.base.style().get_box().display),
                LayoutDisplay::GeneratingBox(DisplayGeneratingBox::LayoutInternal(
                    DisplayLayoutInternal::TableColumn | DisplayLayoutInternal::TableColumnGroup,
                ))
            )
        {
            continue;
        }
        let Fragment::Box(child) = child else {
            return Err(TableGroupUnsupportedReason::UnsupportedLayout);
        };
        let info = child
            .specific_layout_info()
            .ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;
        match *info {
            SpecificLayoutInfo::TableRow {
                row_index,
                row_group_index: None,
                has_rowspan,
            } => {
                let rect = child.base.rect();
                let block_start = grid_block_start + rect.origin.y;
                let cells = retained_table_cells(
                    child,
                    row_index,
                    block_start,
                    &mut cell_fragments,
                    &mut retained_cell_fragments,
                    &mut split_containers,
                )
                .ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;
                if !collapsed_grid {
                    for cell in &cells {
                        has_borders |= separate_table_border_profile(cell.fragment)
                            .ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;
                    }
                }
                rows.push(TableRow {
                    row_index,
                    row_group_index: None,
                    cell_count: cells.len(),
                    has_rowspan,
                    block_start,
                    block_size: rect.size.height,
                    breaks: fragment_page_breaks(child),
                });
                row_fragments.push(child.as_ref());
                row_cells.push(cells);
            },
            SpecificLayoutInfo::TableRowGroup {
                row_group_index,
                repeated,
            } => {
                drop(info);
                let first_row_index = rows.len();
                let group_breaks = fragment_page_breaks(child);
                let kind = match LayoutDisplay::from(child.style().get_box().display) {
                    LayoutDisplay::GeneratingBox(DisplayGeneratingBox::LayoutInternal(
                        DisplayLayoutInternal::TableHeaderGroup,
                    )) => TableRowGroupKind::Header,
                    LayoutDisplay::GeneratingBox(DisplayGeneratingBox::LayoutInternal(
                        DisplayLayoutInternal::TableFooterGroup,
                    )) => TableRowGroupKind::Footer,
                    LayoutDisplay::GeneratingBox(DisplayGeneratingBox::LayoutInternal(
                        DisplayLayoutInternal::TableRowGroup,
                    )) => TableRowGroupKind::Body,
                    _ => return Err(TableGroupUnsupportedReason::UnsupportedLayout),
                };
                if repeated != (kind != TableRowGroupKind::Body) {
                    return Err(TableGroupUnsupportedReason::UnsupportedLayout);
                }
                let group_block_start = grid_block_start + child.base.rect().origin.y;
                for row in &child.children {
                    let Fragment::Box(row) = row else {
                        return Err(TableGroupUnsupportedReason::UnsupportedLayout);
                    };
                    let row_info = row
                        .specific_layout_info()
                        .ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;
                    let SpecificLayoutInfo::TableRow {
                        row_index,
                        row_group_index: Some(actual_group_index),
                        has_rowspan,
                    } = *row_info
                    else {
                        return Err(TableGroupUnsupportedReason::UnsupportedLayout);
                    };
                    if actual_group_index != row_group_index {
                        return Err(TableGroupUnsupportedReason::UnsupportedLayout);
                    }
                    let rect = row.base.rect();
                    let block_start = group_block_start + rect.origin.y;
                    let cells = retained_table_cells(
                        row,
                        row_index,
                        block_start,
                        &mut cell_fragments,
                        &mut retained_cell_fragments,
                        &mut split_containers,
                    )
                    .ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;
                    if !collapsed_grid {
                        for cell in &cells {
                            has_borders |= separate_table_border_profile(cell.fragment)
                                .ok_or(TableGroupUnsupportedReason::UnsupportedLayout)?;
                        }
                    }
                    rows.push(TableRow {
                        row_index,
                        row_group_index: Some(row_group_index),
                        cell_count: cells.len(),
                        has_rowspan,
                        block_start,
                        block_size: rect.size.height,
                        breaks: fragment_page_breaks(row),
                    });
                    row_fragments.push(row.as_ref());
                    row_cells.push(cells);
                }
                if first_row_index < rows.len() {
                    groups.push(TableRowGroup {
                        tag_id: child.base.tag.map(|tag| tag.to_display_list_fragment_id()),
                        row_group_index,
                        first_row_index,
                        end_row_index: rows.len(),
                        block_start: group_block_start,
                        block_size: child.base.rect().size.height,
                        kind,
                        breaks: group_breaks,
                    });
                    group_fragments.push(child.as_ref());
                }
            },
            _ => return Err(TableGroupUnsupportedReason::UnsupportedLayout),
        }
    }
    if rows.is_empty() ||
        rows.iter()
            .enumerate()
            .any(|(expected, row)| row.row_index != expected)
    {
        return Err(TableGroupUnsupportedReason::UnsupportedLayout);
    }
    let headers = groups
        .iter()
        .filter(|group| group.kind == TableRowGroupKind::Header)
        .collect::<Vec<_>>();
    let footers = groups
        .iter()
        .filter(|group| group.kind == TableRowGroupKind::Footer)
        .collect::<Vec<_>>();
    if footers.len() > 1 {
        return Err(TableGroupUnsupportedReason::MultipleFooters);
    }
    if headers.len() > 1 ||
        headers
            .first()
            .is_some_and(|group| group.first_row_index != 0) ||
        footers
            .first()
            .is_some_and(|group| group.end_row_index != rows.len())
    {
        return Err(TableGroupUnsupportedReason::UnsupportedLayout);
    }
    // An intact border grid does not need a repeating header. Continuation
    // capture is checked after placement, when row translations are known.
    if collapsed_grid && rows.iter().any(|row| row.has_rowspan) {
        return Err(TableGroupUnsupportedReason::CollapsedBorders);
    }
    if has_borders && !collapsed_grid {
        let spacing = grid.style().clone_border_spacing();
        if headers.len() != 1 ||
            rows.iter().any(|row| row.has_rowspan) ||
            !spacing.horizontal().is_zero() ||
            !spacing.vertical().is_zero()
        {
            return Err(TableGroupUnsupportedReason::UnsupportedLayout);
        }
    }

    Ok(Some(RetainedTableFragments {
        rows,
        row_fragments,
        row_cells,
        cell_fragments,
        retained_cell_fragments,
        split_containers,
        groups,
        group_fragments,
        bottom_captions,
        grid,
        wrapper,
        has_borders,
    }))
}

pub(crate) fn separate_table_border_profile(fragment: &BoxFragment) -> Option<bool> {
    let style = fragment.style();
    let border = style.get_border();
    if !matches!(&border.border_image_source, Image::None) ||
        !border.border_top_left_radius.0.is_zero() ||
        !border.border_top_right_radius.0.is_zero() ||
        !border.border_bottom_right_radius.0.is_zero() ||
        !border.border_bottom_left_radius.0.is_zero()
    {
        return None;
    }

    let current_color = style.get_inherited_text().clone_color();
    let colors = crate::style_ext::BorderStyleColor::from_border(border, &current_color);
    let mut expected = None;
    for (width, side) in [
        (fragment.border.top, &colors.top),
        (fragment.border.right, &colors.right),
        (fragment.border.bottom, &colors.bottom),
        (fragment.border.left, &colors.left),
    ] {
        let color = side.color.clone().to_color_space(ColorSpace::Srgb);
        if width <= Au::zero() || color.alpha <= 0.0 {
            continue;
        }
        if side.style != BorderStyle::Solid {
            return None;
        }
        let value = (width, color);
        if expected.as_ref().is_some_and(|expected| *expected != value) {
            return None;
        }
        expected = Some(value);
    }
    Some(expected.is_some())
}

fn table_has_captions(fragment: &Fragment) -> bool {
    let Fragment::Box(wrapper) = fragment else {
        return false;
    };
    wrapper.is_table_wrapper() &&
        wrapper.children.iter().any(|child| {
            let Fragment::Box(child) = child else {
                return false;
            };
            !child.is_table_grid() && !child.is_table_grid_with_collapsed_borders()
        })
}

fn retained_table_cells<'a>(
    row: &'a BoxFragment,
    row_index: usize,
    row_block_start: Au,
    cell_fragments: &mut Vec<TableCellFragment>,
    retained_fragments: &mut Vec<RetainedTableCellFragment<'a>>,
    split_containers: &mut Vec<&'a BoxFragment>,
) -> Option<Vec<RetainedTableCell<'a>>> {
    let mut cells = Vec::with_capacity(row.children.len());
    for (cell_index, child) in row.children.iter().enumerate() {
        let Fragment::Box(cell) = child else {
            return None;
        };
        let [Fragment::Positioning(alignment)] = cell.children.as_slice() else {
            return None;
        };
        if alignment.is_line_box() {
            return None;
        }
        let cell_block_start = row_block_start + cell.base.rect().origin.y;
        let alignment_block_start = cell_block_start + alignment.base.rect().origin.y;
        let mut fragment_index = 0;
        for fragment in &alignment.children {
            retain_table_cell_fragment(
                fragment,
                row_index,
                cell_index,
                &mut fragment_index,
                alignment_block_start,
                None,
                cell_fragments,
                retained_fragments,
                split_containers,
            )?;
        }
        cells.push(RetainedTableCell {
            fragment: cell,
            alignment,
        });
    }
    Some(cells)
}

#[allow(clippy::too_many_arguments)]
fn retain_table_cell_fragment<'a>(
    fragment: &'a Fragment,
    row_index: usize,
    cell_index: usize,
    fragment_index: &mut usize,
    parent_block_start: Au,
    split_container_index: Option<usize>,
    cell_fragments: &mut Vec<TableCellFragment>,
    retained_fragments: &mut Vec<RetainedTableCellFragment<'a>>,
    split_containers: &mut Vec<&'a BoxFragment>,
) -> Option<()> {
    if table_cell_fragment_has_excluded_layout(fragment) {
        return None;
    }
    match fragment {
        Fragment::Positioning(positioning) if !positioning.is_line_box() => {
            let block_start = parent_block_start + positioning.base.rect().origin.y;
            for child in &positioning.children {
                retain_table_cell_fragment(
                    child,
                    row_index,
                    cell_index,
                    fragment_index,
                    block_start,
                    split_container_index,
                    cell_fragments,
                    retained_fragments,
                    split_containers,
                )?;
            }
            Some(())
        },
        Fragment::Box(box_fragment)
            if box_fragment.children.len() >= 2 &&
                box_fragment.children.iter().all(
                    |child| matches!(child, Fragment::Positioning(line) if line.is_line_box()),
                ) =>
        {
            let block_start = parent_block_start + box_fragment.base.rect().origin.y;
            let container_index = split_containers.len();
            split_containers.push(box_fragment);
            for child in &box_fragment.children {
                retain_table_cell_fragment(
                    child,
                    row_index,
                    cell_index,
                    fragment_index,
                    block_start,
                    Some(container_index),
                    cell_fragments,
                    retained_fragments,
                    split_containers,
                )?;
            }
            Some(())
        },
        Fragment::Box(_) |
        Fragment::Positioning(_) |
        Fragment::Text(_) |
        Fragment::Image(_) |
        Fragment::IFrame(_) => {
            let base = fragment
                .base()
                .expect("retained cell fragments have geometry");
            let rect = base.rect();
            if rect.size.height <= Au::zero() {
                return Some(());
            }
            cell_fragments.push(TableCellFragment {
                row_index,
                cell_index,
                fragment_index: *fragment_index,
                block_start: parent_block_start + rect.origin.y,
                block_size: rect.size.height,
            });
            retained_fragments.push(RetainedTableCellFragment {
                fragment,
                split_container_index,
            });
            *fragment_index += 1;
            Some(())
        },
        Fragment::LayoutRoot(_) |
        Fragment::Float(_) |
        Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => None,
    }
}

fn table_cell_fragment_has_excluded_layout(fragment: &Fragment) -> bool {
    match fragment {
        Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
            let display = LayoutDisplay::from(box_fragment.style().get_box().display);
            matches!(
                display,
                LayoutDisplay::GeneratingBox(DisplayGeneratingBox::OutsideInside {
                    inside: DisplayInside::Flex | DisplayInside::Grid | DisplayInside::Table,
                    ..
                })
            ) || box_fragment
                .children
                .iter()
                .any(table_cell_fragment_has_excluded_layout)
        },
        Fragment::Positioning(positioning) => positioning
            .children
            .iter()
            .any(table_cell_fragment_has_excluded_layout),
        Fragment::LayoutRoot(_) |
        Fragment::AbsoluteOrFixedPositionedPlaceholder(_) |
        Fragment::Text(_) |
        Fragment::Image(_) |
        Fragment::IFrame(_) => false,
    }
}

struct RetainedLineSource {
    text_content: Arc<String>,
    source_start: usize,
    source_end: usize,
    resume: InlineResumePoint,
}

fn retained_inline_lines<'a>(
    fragment: &'a Fragment,
    placement_state: &PlacementState,
) -> Option<(
    Vec<InlineLine>,
    Vec<&'a crate::fragment_tree::PositioningFragment>,
    &'a BoxFragment,
)> {
    if !placement_state
        .containing_block
        .style
        .writing_mode
        .is_horizontal()
    {
        return None;
    }
    let Fragment::Box(box_fragment) = fragment else {
        return None;
    };
    if box_fragment.padding != PhysicalSides::zero() || box_fragment.border != PhysicalSides::zero()
    {
        return None;
    }
    let content_block_start = placement_state.unplaced_content_block_start(box_fragment)?;
    let line_fragments = box_fragment
        .children
        .iter()
        .map(|fragment| match fragment {
            Fragment::Positioning(line) if line.is_line_box() => Some(line.as_ref()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if line_fragments.len() < 2 {
        return None;
    }

    let mut text_content = None;
    let mut lines = Vec::with_capacity(line_fragments.len());
    for line in &line_fragments {
        let source = retained_line_source(&line.children)?;
        if let Some(existing) = text_content.as_ref() &&
            !Arc::ptr_eq(existing, &source.text_content)
        {
            return None;
        }
        text_content = Some(source.text_content);
        let rect = line
            .base
            .rect()
            .to_logical(placement_state.containing_block);
        lines.push(InlineLine {
            block_start: content_block_start + rect.start_corner.block,
            block_size: rect.size.block,
            source_start: source.source_start,
            source_end: source.source_end,
            resume: source.resume,
        });
    }
    Some((lines, line_fragments, box_fragment))
}

fn retained_line_source(fragments: &[Fragment]) -> Option<RetainedLineSource> {
    let mut text_content = None;
    let mut retained = Vec::new();
    if !collect_retained_line_text(fragments, &mut text_content, &mut retained) ||
        retained.is_empty()
    {
        return None;
    }
    if retained
        .windows(2)
        .any(|pair| pair[1].0.start < pair[0].0.end)
    {
        return None;
    }
    let (first_range, first_source) = &retained[0];
    Some(RetainedLineSource {
        text_content: text_content?,
        source_start: first_range.start,
        source_end: retained.last()?.0.end,
        resume: InlineResumePoint {
            inline_item_index: first_source.inline_item_index,
            text_offset: first_range.start,
            shaping_result_index: first_source.shaping_result_index,
        },
    })
}

fn collect_retained_line_text(
    fragments: &[Fragment],
    text_content: &mut Option<Arc<String>>,
    retained: &mut Vec<(std::ops::Range<usize>, TextFragmentSource)>,
) -> bool {
    for fragment in fragments {
        match fragment {
            Fragment::Text(text) => {
                if text.glyphs.len() != text.text_ranges.len() ||
                    text.glyphs.len() != text.sources.len() ||
                    text.text_ranges.iter().any(|range| {
                        range.start >= range.end || range.end > text.text_content.len()
                    })
                {
                    return false;
                }
                if let Some(existing) = text_content.as_ref() {
                    if !Arc::ptr_eq(existing, &text.text_content) {
                        return false;
                    }
                } else {
                    *text_content = Some(text.text_content.clone());
                }
                retained.extend(
                    text.text_ranges
                        .iter()
                        .cloned()
                        .zip(text.sources.iter().copied()),
                );
            },
            Fragment::Box(box_fragment) => {
                if !collect_retained_line_text(&box_fragment.children, text_content, retained) {
                    return false;
                }
            },
            Fragment::Positioning(positioning) => {
                if !collect_retained_line_text(&positioning.children, text_content, retained) {
                    return false;
                }
            },
            _ => return false,
        }
    }
    true
}

impl BlockLevelBox {
    #[allow(clippy::too_many_arguments)]
    fn layout(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
        sequential_layout_state: Option<&mut SequentialLayoutState>,
        collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
    ) -> Fragment {
        let fragment = match self {
            BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) => {
                Fragment::Box(
                    same_formatting_context_block.layout_in_flow_non_replaced_block_level_cached(
                        layout_context,
                        positioning_context,
                        containing_block,
                        sequential_layout_state,
                        collapsible_with_parent_start_margin,
                        ignore_block_margins_for_stretch,
                        has_inline_parent,
                    ),
                )
            },
            BlockLevelBox::Independent(independent) => Fragment::Box(
                positioning_context
                    .layout_maybe_position_relative_fragment(
                        layout_context,
                        containing_block,
                        &independent.base,
                        |positioning_context| {
                            independent.layout_in_flow_block_level(
                                layout_context,
                                positioning_context,
                                containing_block,
                                sequential_layout_state,
                                ignore_block_margins_for_stretch,
                                has_inline_parent,
                            )
                        },
                    )
                    .into(),
            ),
            BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(box_) => {
                // The static position of zero here is incorrect, however we do not know
                // the correct positioning until later, in place_block_level_fragment, and
                // this value will be adjusted there.
                let hoisted_box = AbsolutelyPositionedBox::to_hoisted(
                    box_.clone(),
                    // This is incorrect, however we do not know the correct positioning
                    // until later, in PlacementState::place_fragment, and this value will be
                    // adjusted there
                    PhysicalRect::zero(),
                    LogicalVec2 {
                        inline: AlignFlags::START,
                        block: AlignFlags::START,
                    },
                    containing_block.style.writing_mode,
                );
                let hoisted_fragment = hoisted_box.fragment.clone();
                positioning_context.push(hoisted_box);
                Fragment::AbsoluteOrFixedPositionedPlaceholder(hoisted_fragment)
            },
            BlockLevelBox::OutOfFlowFloatBox(float_box) => Fragment::Float(
                float_box
                    .layout(layout_context, positioning_context, containing_block)
                    .into(),
            ),
            BlockLevelBox::OutsideMarker(outside_marker) => {
                outside_marker.layout(layout_context, containing_block, positioning_context)
            },
        };

        self.with_base(|base| base.set_fragment(fragment.clone()));

        fragment
    }

    fn inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        let independent_formatting_context = match self {
            BlockLevelBox::Independent(independent) => independent,
            BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(box_) => &box_.borrow().context,
            BlockLevelBox::OutOfFlowFloatBox(float_box) => &float_box.contents,
            BlockLevelBox::OutsideMarker(outside_marker) => &outside_marker.context,
            BlockLevelBox::SameFormattingContextBlock(same_formatting_context_block) => {
                return same_formatting_context_block
                    .inline_content_sizes(layout_context, constraint_space);
            },
        };
        independent_formatting_context.inline_content_sizes(layout_context, constraint_space)
    }
}

impl IndependentFormattingContext {
    /// Lay out an in-flow block-level box that establishes an independent
    /// formatting context in its containing formatting context.
    ///
    /// - <https://drafts.csswg.org/css2/visudet.html#blockwidth>
    /// - <https://drafts.csswg.org/css2/visudet.html#block-replaced-width>
    /// - <https://drafts.csswg.org/css2/visudet.html#normal-block>
    /// - <https://drafts.csswg.org/css2/visudet.html#inline-replaced-height>
    pub(crate) fn layout_in_flow_block_level(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
        sequential_layout_state: Option<&mut SequentialLayoutState>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
    ) -> BoxFragment {
        if let Some(sequential_layout_state) = sequential_layout_state {
            return self.layout_in_flow_block_level_sequentially(
                layout_context,
                positioning_context,
                containing_block,
                sequential_layout_state,
                ignore_block_margins_for_stretch,
                has_inline_parent,
            );
        }

        let get_inline_content_sizes = |constraint_space: &ConstraintSpace| {
            self.inline_content_sizes(layout_context, constraint_space)
                .sizes
        };
        let layout_style = self.layout_style();
        let ContainingBlockPaddingAndBorder {
            containing_block: containing_block_for_children,
            pbm,
            block_sizes,
            depends_on_block_constraints,
            available_block_size,
            justify_self,
            preferred_aspect_ratio,
        } = solve_containing_block_padding_and_border_for_in_flow_box(
            containing_block,
            &layout_style,
            get_inline_content_sizes,
            ignore_block_margins_for_stretch,
            Some(self),
            has_inline_parent,
        );

        let lazy_block_size = LazySize::new(
            &block_sizes,
            Direction::Block,
            Size::FitContent,
            Au::zero,
            available_block_size,
            layout_style.is_table(),
        );

        let layout = self.layout(
            layout_context,
            positioning_context,
            &containing_block_for_children,
            containing_block,
            preferred_aspect_ratio,
            &lazy_block_size,
        );

        let inline_size = layout
            .content_inline_size_for_table
            .unwrap_or(containing_block_for_children.size.inline);
        let block_size = lazy_block_size.resolve(|| layout.content_block_size);

        let ResolvedMargins {
            margin,
            effective_margin_inline_start,
        } = solve_margins(containing_block, &pbm, inline_size, justify_self);

        let content_rect = LogicalRect {
            start_corner: LogicalVec2 {
                block: pbm.padding.block_start + pbm.border.block_start,
                inline: pbm.padding.inline_start +
                    pbm.border.inline_start +
                    effective_margin_inline_start,
            },
            size: LogicalVec2 {
                block: block_size,
                inline: inline_size,
            },
        };

        let block_margins_collapsed_with_children = CollapsedBlockMargins::from_margin(&margin);
        let containing_block_writing_mode = containing_block.style.writing_mode;

        let mut base_fragment_info = self.base.base_fragment_info;
        if depends_on_block_constraints {
            base_fragment_info.flags.insert(
                FragmentFlags::SIZE_DEPENDS_ON_BLOCK_CONSTRAINTS_AND_CAN_BE_CHILD_OF_FLEX_ITEM,
            );
        }
        BoxFragment::new(
            base_fragment_info,
            self.base.style.clone(),
            layout.fragments,
            content_rect.as_physical(Some(containing_block)),
            pbm.padding.to_physical(containing_block_writing_mode),
            pbm.border.to_physical(containing_block_writing_mode),
            margin.to_physical(containing_block_writing_mode),
            layout.specific_layout_info,
        )
        .with_baselines(layout.baselines)
        .with_block_level_layout_info(block_margins_collapsed_with_children, None)
    }

    /// Lay out a normal in flow non-replaced block that establishes an independent
    /// formatting context in its containing formatting context but handling sequential
    /// layout concerns, such clearing and placing the content next to floats.
    fn layout_in_flow_block_level_sequentially(
        &self,
        layout_context: &LayoutContext<'_>,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock<'_>,
        sequential_layout_state: &mut SequentialLayoutState,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
    ) -> BoxFragment {
        let style = &self.base.style;
        let containing_block_writing_mode = containing_block.style.writing_mode;
        let ContentBoxSizesAndPBM {
            content_box_sizes,
            pbm,
            depends_on_block_constraints,
            ..
        } = self
            .layout_style()
            .content_box_sizes_and_padding_border_margin(&containing_block.into());

        let (margin_block_start, margin_block_end) =
            solve_block_margins_for_in_flow_block_level(&pbm);
        let collapsed_margin_block_start = CollapsedMargin::new(margin_block_start);

        // From https://drafts.csswg.org/css2/#floats:
        // "The border box of a table, a block-level replaced element, or an element in
        //  the normal flow that establishes a new block formatting context (such as an
        //  element with overflow other than visible) must not overlap the margin box of
        //  any floats in the same block formatting context as the element itself. If
        //  necessary, implementations should clear the said element by placing it below
        //  any preceding floats, but may place it adjacent to such floats if there is
        //  sufficient space. They may even make the border box of said element narrower
        //  than defined by section 10.3.3. CSS 2 does not define when a UA may put said
        //  element next to the float or by how much said element may become narrower."
        let mut content_size;
        let mut layout;
        let mut placement_rect;

        // First compute the clear position required by the 'clear' property.
        // The code below may then add extra clearance when the element can't fit
        // next to floats not covered by 'clear'.
        let clear_position = sequential_layout_state.calculate_clear_position(
            Clear::from_style_and_container_writing_mode(style, containing_block_writing_mode),
            &collapsed_margin_block_start,
        );
        let ceiling = clear_position.unwrap_or_else(|| {
            sequential_layout_state.position_without_clearance(&collapsed_margin_block_start)
        });

        // Then compute a tentative block size.
        let pbm_sums = pbm.sums_auto_is_zero(ignore_block_margins_for_stretch);
        let available_block_size = containing_block
            .size
            .block
            .to_definite()
            .map(|block_size| Au::zero().max(block_size - pbm_sums.block));
        let is_table = self.is_table();
        let preferred_aspect_ratio = self.preferred_aspect_ratio(&pbm.padding_border_sums);

        #[derive(Default)]
        struct Cache {
            min_block_size: Au,
            max_block_size: Option<Au>,
            tentative_block_size: SizeConstraint,
            depends_on_stretch_size: bool,
        }
        let mut cache = Cache {
            depends_on_stretch_size: true,
            ..Default::default()
        };

        let update_cache = |cache: &mut Cache, stretch_size| {
            let tentative_block_content_size = self
                .tentative_block_content_size_with_dependency(preferred_aspect_ratio, stretch_size);
            let (preferred_block_size, min_block_size, max_block_size, depends_on_stretch_size) =
                if let Some(result) = tentative_block_content_size {
                    let (block_content_size, depends_on_stretch_size) = result;
                    let (preferred, min, max) = content_box_sizes.block.resolve_each(
                        Size::FitContent,
                        Au::zero,
                        available_block_size,
                        || block_content_size,
                        is_table,
                    );
                    (Some(preferred), min, max, depends_on_stretch_size)
                } else {
                    let (preferred, min, max) = content_box_sizes.block.resolve_each_extrinsic(
                        Size::FitContent,
                        Au::zero(),
                        available_block_size,
                    );
                    (preferred, min, max, false)
                };
            cache.min_block_size = min_block_size;
            cache.max_block_size = max_block_size;
            cache.tentative_block_size =
                SizeConstraint::new(preferred_block_size, min_block_size, max_block_size);
            cache.depends_on_stretch_size = depends_on_stretch_size;
        };

        // With the tentative block size we can compute the inline min/max-content sizes.
        let get_inline_content_sizes = |cache: &Cache| {
            let constraint_space =
                ConstraintSpace::new(cache.tentative_block_size, style, preferred_aspect_ratio);
            self.inline_content_sizes(layout_context, &constraint_space)
                .sizes
        };

        let justify_self = resolve_justify_self(style, containing_block.style, has_inline_parent);
        let automatic_inline_size = automatic_inline_size(justify_self, Some(self));
        let compute_inline_size = |cache: &mut Cache, stretch_size| {
            if cache.depends_on_stretch_size {
                update_cache(cache, stretch_size);
            }
            content_box_sizes.inline.resolve(
                Direction::Inline,
                automatic_inline_size,
                Au::zero,
                Some(stretch_size),
                || get_inline_content_sizes(cache),
                is_table,
            )
        };

        let get_lazy_block_size = || {
            LazySize::new(
                &content_box_sizes.block,
                Direction::Block,
                Size::FitContent,
                Au::zero,
                available_block_size,
                is_table,
            )
        };

        // The final inline size can depend on the available space, which depends on where
        // we are placing the box, since floats reduce the available space.
        // Here we assume that `compute_inline_size()` is a monotonically increasing function
        // with respect to the available space. Therefore, if we get the same result for 0
        // and for MAX_AU, it means that the function is constant.
        // TODO: `compute_inline_size()` may not be monotonic with `calc-size()`. For example,
        // `calc-size(stretch, (1px / (size + 1px) + sign(size)) * 1px)` would result in 1px
        // both when the available space is zero and infinity, but it's not constant.
        let inline_size_with_max_available_space = compute_inline_size(&mut cache, MAX_AU);
        let inline_size_with_no_available_space = compute_inline_size(&mut cache, Au::zero());
        if inline_size_with_no_available_space == inline_size_with_max_available_space {
            // If the inline size doesn't depend on the available inline space, we can just
            // compute it with an available inline space of zero. Then, after layout we can
            // compute the block size, and finally place among floats.
            let inline_size = inline_size_with_no_available_space;
            let lazy_block_size = get_lazy_block_size();
            layout = self.layout(
                layout_context,
                positioning_context,
                &ContainingBlock {
                    size: ContainingBlockSize {
                        inline: inline_size,
                        // `cache.tentative_block_size` can only depend on the inline stretch size
                        // for replaced elements, whose layout doesn't use the block size of the
                        // containing block for children.
                        block: cache.tentative_block_size,
                    },
                    style,
                },
                containing_block,
                preferred_aspect_ratio,
                &lazy_block_size,
            );

            content_size = LogicalVec2 {
                block: lazy_block_size.resolve(|| layout.content_block_size),
                inline: layout.content_inline_size_for_table.unwrap_or(inline_size),
            };

            let mut placement = PlacementAmongFloats::new(
                &sequential_layout_state.floats,
                ceiling,
                content_size + pbm.padding_border_sums,
                &pbm,
            );
            placement_rect = placement.place();
        } else {
            // If the inline size depends on the available space, then we need to iterate
            // the various placement candidates, resolve both the inline and block sizes
            // on each one placement area, and then check if the box actually fits it.
            // As an optimization, we first compute a lower bound of the final box size,
            // and skip placement candidates where not even the lower bound would fit.
            let minimum_size_of_block = LogicalVec2 {
                // For the lower bound of the inline size, simply assume no available space.
                // TODO: this won't work for things like `calc-size(stretch, 100px - size)`,
                // which should result in a bigger size when the available space gets smaller.
                inline: inline_size_with_no_available_space,
                // For the lower bound of the block size, also use the cached data that was
                // computed with no inline available space. If there is a dependency, it will
                // be monotonically increasing.
                // TODO: won't work e.g. for `block-size: calc-size(max-content, 100px - size)`
                // on a stretchable replaced element with an aspect ratio of 1/1: when the
                // inline available space is 0, it will resolve to 100px, but for 100px it
                // will resolve to 0.
                block: match cache.tentative_block_size {
                    // If we were able to resolve the preferred and maximum block sizes,
                    // use the tentative block size (it takes the 3 sizes into account).
                    SizeConstraint::Definite(size) if cache.max_block_size.is_some() => size,
                    // Oherwise the preferred or maximum block size might end up being zero,
                    // so can only rely on the minimum block size.
                    _ => cache.min_block_size,
                },
            } + pbm.padding_border_sums;
            let mut placement = PlacementAmongFloats::new(
                &sequential_layout_state.floats,
                ceiling,
                minimum_size_of_block,
                &pbm,
            );

            loop {
                // First try to place the block using the minimum size as the object size.
                placement_rect = placement.place();
                let available_inline_size =
                    placement_rect.size.inline - pbm.padding_border_sums.inline;
                let proposed_inline_size = compute_inline_size(&mut cache, available_inline_size);

                // Now lay out the block using the inline size we calculated from the placement.
                // Later we'll check to see if the resulting block size is compatible with the
                // placement.
                let positioning_context_length = positioning_context.len();
                let lazy_block_size = get_lazy_block_size();
                layout = self.layout(
                    layout_context,
                    positioning_context,
                    &ContainingBlock {
                        size: ContainingBlockSize {
                            inline: proposed_inline_size,
                            block: cache.tentative_block_size,
                        },
                        style,
                    },
                    containing_block,
                    preferred_aspect_ratio,
                    &lazy_block_size,
                );

                let inline_size = if let Some(inline_size) = layout.content_inline_size_for_table {
                    // This is a table that ended up being smaller than predicted because of
                    // collapsed columns. Note we don't backtrack to consider areas that we
                    // previously thought weren't big enough.
                    // TODO: Should `minimum_size_of_block.inline` be zero for tables?
                    debug_assert!(inline_size < proposed_inline_size);
                    inline_size
                } else {
                    proposed_inline_size
                };
                content_size = LogicalVec2 {
                    block: lazy_block_size.resolve(|| layout.content_block_size),
                    inline: inline_size,
                };

                // Now we know the block size of this attempted layout of a box with block
                // size of auto. Try to fit it into our precalculated placement among the
                // floats. If it fits, then we can stop trying layout candidates.
                if placement.try_to_expand_for_auto_block_size(
                    content_size.block + pbm.padding_border_sums.block,
                    &placement_rect.size,
                ) {
                    break;
                }

                // The previous attempt to lay out this independent formatting context
                // among the floats did not work, so we must unhoist any boxes from that
                // attempt.
                positioning_context.truncate(&positioning_context_length);
            }
        }

        // Only set clearance if we would have cleared or the placement among floats moves
        // the block further in the block direction. These two situations are the ones that
        // prevent margin collapse.
        let has_clearance = clear_position.is_some() || placement_rect.start_corner.block > ceiling;
        let clearance = has_clearance.then(|| {
            placement_rect.start_corner.block -
                sequential_layout_state
                    .position_with_zero_clearance(&collapsed_margin_block_start)
        });

        let ((margin_inline_start, margin_inline_end), effective_margin_inline_start) =
            solve_inline_margins_avoiding_floats(
                sequential_layout_state,
                containing_block,
                &pbm,
                content_size.inline + pbm.padding_border_sums.inline,
                placement_rect,
                justify_self,
            );

        let margin = LogicalSides {
            inline_start: margin_inline_start,
            inline_end: margin_inline_end,
            block_start: margin_block_start,
            block_end: margin_block_end,
        };

        // Clearance prevents margin collapse between this block and previous ones,
        // so in that case collapse margins before adjoining them below.
        if clearance.is_some() {
            sequential_layout_state.commit_margin();
        }
        sequential_layout_state.adjoin_assign(&collapsed_margin_block_start);

        // Margins can never collapse into independent formatting contexts.
        sequential_layout_state.commit_margin();
        sequential_layout_state.advance_block_position(
            pbm.padding_border_sums.block + content_size.block + clearance.unwrap_or_else(Au::zero),
        );
        sequential_layout_state.adjoin_assign(&CollapsedMargin::new(margin.block_end));

        let content_rect = LogicalRect {
            start_corner: LogicalVec2 {
                block: pbm.padding.block_start +
                    pbm.border.block_start +
                    clearance.unwrap_or_else(Au::zero),
                inline: pbm.padding.inline_start +
                    pbm.border.inline_start +
                    effective_margin_inline_start,
            },
            size: content_size,
        };

        let mut base_fragment_info = self.base.base_fragment_info;
        if depends_on_block_constraints {
            base_fragment_info.flags.insert(
                FragmentFlags::SIZE_DEPENDS_ON_BLOCK_CONSTRAINTS_AND_CAN_BE_CHILD_OF_FLEX_ITEM,
            );
        }

        BoxFragment::new(
            base_fragment_info,
            style.clone(),
            layout.fragments,
            content_rect.as_physical(Some(containing_block)),
            pbm.padding.to_physical(containing_block_writing_mode),
            pbm.border.to_physical(containing_block_writing_mode),
            margin.to_physical(containing_block_writing_mode),
            layout.specific_layout_info,
        )
        .with_baselines(layout.baselines)
        .with_block_level_layout_info(CollapsedBlockMargins::from_margin(&margin), clearance)
    }
}

struct ContainingBlockPaddingAndBorder<'a> {
    containing_block: ContainingBlock<'a>,
    pbm: PaddingBorderMargin,
    block_sizes: Sizes,
    depends_on_block_constraints: bool,
    available_block_size: Option<Au>,
    justify_self: AlignFlags,
    preferred_aspect_ratio: Option<AspectRatio>,
}

struct ResolvedMargins {
    /// Used value for the margin properties, as exposed in getComputedStyle().
    pub margin: LogicalSides<Au>,

    /// Distance between the border box and the containing block on the inline-start side.
    /// This is typically the same as the inline-start margin, but can be greater when
    /// the box is justified within the free space in the containing block.
    /// The reason we aren't just adjusting the used margin-inline-start is that
    /// this shouldn't be observable via getComputedStyle().
    /// <https://drafts.csswg.org/css-align/#justify-self-property>
    pub effective_margin_inline_start: Au,
}

/// Given the style for an in-flow box and its containing block, determine the containing
/// block for its children.
/// Note that in the presence of floats, this shouldn't be used for a block-level box
/// that establishes an independent formatting context (or is replaced), since the
/// inline size could then be incorrect.
fn solve_containing_block_padding_and_border_for_in_flow_box<'a>(
    containing_block: &ContainingBlock<'_>,
    layout_style: &'a LayoutStyle,
    get_inline_content_sizes: impl FnOnce(&ConstraintSpace) -> ContentSizes,
    ignore_block_margins_for_stretch: LogicalSides1D<bool>,
    context: Option<&IndependentFormattingContext>,
    has_inline_parent: bool,
) -> ContainingBlockPaddingAndBorder<'a> {
    let style = layout_style.style();
    if matches!(style.pseudo(), Some(PseudoElement::ServoAnonymousBox)) {
        // <https://drafts.csswg.org/css2/#anonymous-block-level>
        // > Anonymous block boxes are ignored when resolving percentage values that would
        // > refer to it: the closest non-anonymous ancestor box is used instead.
        let containing_block_for_children = ContainingBlock {
            size: ContainingBlockSize {
                inline: containing_block.size.inline,
                block: containing_block.size.block,
            },
            style,
        };
        // <https://drafts.csswg.org/css2/#anonymous-block-level>
        // > Non-inherited properties have their initial value.
        return ContainingBlockPaddingAndBorder {
            containing_block: containing_block_for_children,
            pbm: PaddingBorderMargin::zero(),
            block_sizes: Sizes::default(),
            depends_on_block_constraints: false,
            // The available block size may actually be definite, but it should be irrelevant
            // since the sizing properties are set to their initial value.
            available_block_size: None,
            // The initial `justify-self` is `auto`, but use `normal` (behaving as `stretch`).
            // This is being discussed in <https://github.com/w3c/csswg-drafts/issues/11461>.
            justify_self: AlignFlags::NORMAL,
            preferred_aspect_ratio: None,
        };
    }

    let ContentBoxSizesAndPBM {
        content_box_sizes,
        pbm,
        depends_on_block_constraints,
        ..
    } = layout_style.content_box_sizes_and_padding_border_margin(&containing_block.into());

    let pbm_sums = pbm.sums_auto_is_zero(ignore_block_margins_for_stretch);
    let available_inline_size = Au::zero().max(containing_block.size.inline - pbm_sums.inline);
    let available_block_size = containing_block
        .size
        .block
        .to_definite()
        .map(|block_size| Au::zero().max(block_size - pbm_sums.block));

    // TODO: support preferred aspect ratios on boxes that don't establish an independent
    // formatting context.
    let preferred_aspect_ratio =
        context.and_then(|context| context.preferred_aspect_ratio(&pbm.padding_border_sums));
    let is_table = layout_style.is_table();

    // https://drafts.csswg.org/css2/#the-height-property
    // https://drafts.csswg.org/css2/visudet.html#min-max-heights
    let tentative_block_content_size = context.and_then(|context| {
        context.tentative_block_content_size(preferred_aspect_ratio, available_inline_size)
    });
    let tentative_block_size = if let Some(block_content_size) = tentative_block_content_size {
        SizeConstraint::Definite(content_box_sizes.block.resolve(
            Direction::Block,
            Size::FitContent,
            Au::zero,
            available_block_size,
            || block_content_size,
            is_table,
        ))
    } else {
        content_box_sizes.block.resolve_extrinsic(
            Size::FitContent,
            Au::zero(),
            available_block_size,
        )
    };

    // https://drafts.csswg.org/css2/#the-width-property
    // https://drafts.csswg.org/css2/visudet.html#min-max-widths
    let get_inline_content_sizes = || {
        get_inline_content_sizes(&ConstraintSpace::new(
            tentative_block_size,
            style,
            preferred_aspect_ratio,
        ))
    };
    let justify_self = resolve_justify_self(style, containing_block.style, has_inline_parent);
    let inline_size = content_box_sizes.inline.resolve(
        Direction::Inline,
        automatic_inline_size(justify_self, context),
        Au::zero,
        Some(available_inline_size),
        get_inline_content_sizes,
        is_table,
    );

    let containing_block_for_children = ContainingBlock {
        size: ContainingBlockSize {
            inline: inline_size,
            block: tentative_block_size,
        },
        style,
    };
    // https://drafts.csswg.org/css-writing-modes/#orthogonal-flows
    assert_eq!(
        containing_block.style.writing_mode.is_horizontal(),
        containing_block_for_children
            .style
            .writing_mode
            .is_horizontal(),
        "Vertical writing modes are not supported yet"
    );
    ContainingBlockPaddingAndBorder {
        containing_block: containing_block_for_children,
        pbm,
        block_sizes: content_box_sizes.block,
        depends_on_block_constraints,
        available_block_size,
        justify_self,
        preferred_aspect_ratio,
    }
}

/// Given the containing block and size of an in-flow box, determine the margins.
/// Note that in the presence of floats, this shouldn't be used for a block-level box
/// that establishes an independent formatting context (or is replaced), since the
/// margins could then be incorrect.
fn solve_margins(
    containing_block: &ContainingBlock<'_>,
    pbm: &PaddingBorderMargin,
    inline_size: Au,
    justify_self: AlignFlags,
) -> ResolvedMargins {
    let (inline_margins, effective_margin_inline_start) =
        solve_inline_margins_for_in_flow_block_level(
            containing_block,
            pbm,
            inline_size,
            justify_self,
        );
    let block_margins = solve_block_margins_for_in_flow_block_level(pbm);
    ResolvedMargins {
        margin: LogicalSides {
            inline_start: inline_margins.0,
            inline_end: inline_margins.1,
            block_start: block_margins.0,
            block_end: block_margins.1,
        },
        effective_margin_inline_start,
    }
}

/// Resolves 'auto' margins of an in-flow block-level box in the block axis.
/// <https://drafts.csswg.org/css2/#normal-block>
/// <https://drafts.csswg.org/css2/#block-root-margin>
fn solve_block_margins_for_in_flow_block_level(pbm: &PaddingBorderMargin) -> (Au, Au) {
    (
        pbm.margin.block_start.auto_is(Au::zero),
        pbm.margin.block_end.auto_is(Au::zero),
    )
}

/// Resolves the `justify-self` value, preserving flags.
fn resolve_justify_self(
    style: &ComputedValues,
    containing_block_style: &ComputedValues,
    has_inline_parent: bool,
) -> AlignFlags {
    // `justify-self: auto` behaves as the computed `justify-items` value of the parent box.
    // The parent box is generally the containing block, but it can also be an inline box.
    // In that case, since `justify-items` doesn't apply to inline boxes, we need to treat
    // `justify-self: auto` as `normal`.
    // See the resolution in <https://github.com/w3c/csswg-drafts/issues/11462>.
    let alignment = match style.clone_justify_self().0 {
        AlignFlags::AUTO if has_inline_parent => AlignFlags::NORMAL,
        AlignFlags::AUTO => containing_block_style.clone_justify_items().computed.0.0,
        alignment => alignment,
    };
    let is_ltr = |style: &ComputedValues| style.writing_mode.line_left_is_inline_start();
    let alignment_value = match alignment.value() {
        AlignFlags::LEFT if is_ltr(containing_block_style) => AlignFlags::START,
        AlignFlags::LEFT => AlignFlags::END,
        AlignFlags::RIGHT if is_ltr(containing_block_style) => AlignFlags::END,
        AlignFlags::RIGHT => AlignFlags::START,
        AlignFlags::SELF_START if is_ltr(containing_block_style) == is_ltr(style) => {
            AlignFlags::START
        },
        AlignFlags::SELF_START => AlignFlags::END,
        AlignFlags::SELF_END if is_ltr(containing_block_style) == is_ltr(style) => AlignFlags::END,
        AlignFlags::SELF_END => AlignFlags::START,
        alignment_value => alignment_value,
    };
    alignment.flags() | alignment_value
}

/// Determines the automatic size for the inline axis of a block-level box.
/// <https://drafts.csswg.org/css-sizing-3/#automatic-size>
#[inline]
fn automatic_inline_size<T>(
    justify_self: AlignFlags,
    context: Option<&IndependentFormattingContext>,
) -> Size<T> {
    let normal_stretches = || {
        !context.is_some_and(|context| {
            context
                .base
                .base_fragment_info
                .flags
                .intersects(FragmentFlags::IS_REPLACED | FragmentFlags::IS_WIDGET) ||
                context.is_table()
        })
    };
    match justify_self {
        AlignFlags::STRETCH => Size::Stretch,
        AlignFlags::NORMAL if normal_stretches() => Size::Stretch,
        _ => Size::FitContent,
    }
}

/// Justifies a block-level box, distributing the free space according to `justify-self`.
/// Note `<center>` and `<div align>` are implemented via internal 'text-align' values,
/// which are also handled here.
/// The provided free space should already take margins into account. In particular,
/// it should be zero if there is an auto margin.
/// <https://drafts.csswg.org/css-align/#justify-block>
fn justify_self_alignment(
    containing_block: &ContainingBlock,
    free_space: Au,
    justify_self: AlignFlags,
) -> Au {
    let mut alignment = justify_self.value();
    let is_safe = justify_self.flags() == AlignFlags::SAFE || alignment == AlignFlags::NORMAL;
    if is_safe && free_space <= Au::zero() {
        alignment = AlignFlags::START
    }
    match alignment {
        AlignFlags::NORMAL => {},
        AlignFlags::CENTER => return free_space / 2,
        AlignFlags::END => return free_space,
        _ => return Au::zero(),
    }

    // For `justify-self: normal`, fall back to the special 'text-align' values.
    let style = containing_block.style;
    match style.clone_text_align() {
        TextAlignKeyword::MozCenter => free_space / 2,
        TextAlignKeyword::MozLeft if !style.writing_mode.line_left_is_inline_start() => free_space,
        TextAlignKeyword::MozRight if style.writing_mode.line_left_is_inline_start() => free_space,
        _ => Au::zero(),
    }
}

/// Resolves 'auto' margins of an in-flow block-level box in the inline axis,
/// distributing the free space in the containing block.
///
/// This is based on CSS2.1 § 10.3.3 <https://drafts.csswg.org/css2/#blockwidth>
/// but without adjusting the margins in "over-contrained" cases, as mandated by
/// <https://drafts.csswg.org/css-align/#justify-block>.
///
/// Note that in the presence of floats, this shouldn't be used for a block-level box
/// that establishes an independent formatting context (or is replaced).
///
/// In addition to the used margins, it also returns the effective margin-inline-start
/// (see ContainingBlockPaddingAndBorder).
fn solve_inline_margins_for_in_flow_block_level(
    containing_block: &ContainingBlock,
    pbm: &PaddingBorderMargin,
    inline_size: Au,
    justify_self: AlignFlags,
) -> ((Au, Au), Au) {
    let free_space = containing_block.size.inline - pbm.padding_border_sums.inline - inline_size;
    let mut justification = Au::zero();
    let inline_margins = match (pbm.margin.inline_start, pbm.margin.inline_end) {
        (AuOrAuto::Auto, AuOrAuto::Auto) => {
            let start = Au::zero().max(free_space / 2);
            (start, free_space - start)
        },
        (AuOrAuto::Auto, AuOrAuto::LengthPercentage(end)) => {
            (Au::zero().max(free_space - end), end)
        },
        (AuOrAuto::LengthPercentage(start), AuOrAuto::Auto) => (start, free_space - start),
        (AuOrAuto::LengthPercentage(start), AuOrAuto::LengthPercentage(end)) => {
            // In the cases above, the free space is zero after taking 'auto' margins into account.
            // But here we may still have some free space to perform 'justify-self' alignment.
            // This aligns the margin box within the containing block, or in other words,
            // aligns the border box within the margin-shrunken containing block.
            justification =
                justify_self_alignment(containing_block, free_space - start - end, justify_self);
            (start, end)
        },
    };
    let effective_margin_inline_start = inline_margins.0 + justification;
    (inline_margins, effective_margin_inline_start)
}

/// Resolves 'auto' margins of an in-flow block-level box in the inline axis
/// similarly to |solve_inline_margins_for_in_flow_block_level|. However,
/// they align within the provided rect (instead of the containing block),
/// to avoid overlapping floats.
/// In addition to the used margins, it also returns the effective
/// margin-inline-start (see ContainingBlockPaddingAndBorder).
/// It may differ from the used inline-start margin if the computed value
/// wasn't 'auto' and there are floats to avoid or the box is justified.
/// See <https://github.com/w3c/csswg-drafts/issues/9174>
fn solve_inline_margins_avoiding_floats(
    sequential_layout_state: &SequentialLayoutState,
    containing_block: &ContainingBlock,
    pbm: &PaddingBorderMargin,
    inline_size: Au,
    placement_rect: LogicalRect<Au>,
    justify_self: AlignFlags,
) -> ((Au, Au), Au) {
    // PlacementAmongFloats should guarantee that the inline size of the placement rect
    // is at least as big as `inline_size`. However, that may fail when dealing with
    // huge sizes that need to be saturated to MAX_AU, so floor by zero. See #37312.
    let free_space = Au::zero().max(placement_rect.size.inline - inline_size);
    let cb_info = &sequential_layout_state.floats.containing_block_info;
    let start_adjustment = placement_rect.start_corner.inline - cb_info.inline_start;
    let end_adjustment = cb_info.inline_end - placement_rect.max_inline_position();
    let mut justification = Au::zero();
    let inline_margins = match (pbm.margin.inline_start, pbm.margin.inline_end) {
        (AuOrAuto::Auto, AuOrAuto::Auto) => {
            let half = free_space / 2;
            (start_adjustment + half, end_adjustment + free_space - half)
        },
        (AuOrAuto::Auto, AuOrAuto::LengthPercentage(end)) => (start_adjustment + free_space, end),
        (AuOrAuto::LengthPercentage(start), AuOrAuto::Auto) => (start, end_adjustment + free_space),
        (AuOrAuto::LengthPercentage(start), AuOrAuto::LengthPercentage(end)) => {
            // The spec says 'justify-self' aligns the margin box within the float-shrunken
            // containing block. That's wrong (https://github.com/w3c/csswg-drafts/issues/9963),
            // and Blink and WebKit are broken anyways. So we match Gecko instead: this aligns
            // the border box within the instersection of the float-shrunken containing-block
            // and the margin-shrunken containing-block.
            justification = justify_self_alignment(containing_block, free_space, justify_self);
            (start, end)
        },
    };
    let effective_margin_inline_start = inline_margins.0.max(start_adjustment) + justification;
    (inline_margins, effective_margin_inline_start)
}

/// State that we maintain when placing blocks.
///
/// In parallel mode, this placement is done after all child blocks are laid out. In
/// sequential mode, this is done right after each block is laid out.
struct PlacementState<'container> {
    next_in_flow_margin_collapses_with_parent_start_margin: bool,
    last_in_flow_margin_collapses_with_parent_end_margin: bool,
    start_margin: CollapsedMargin,
    current_margin: CollapsedMargin,
    current_block_direction_position: Au,
    inflow_baselines: Baselines,
    is_inline_block_context: bool,

    /// If this [`PlacementState`] is laying out a list item with an outside marker. Record the
    /// block size of that marker, because the content block size of the list item needs to be at
    /// least as tall as the marker size -- even though the marker doesn't advance the block
    /// position of the placement.
    marker_block_size: Option<Au>,

    /// The [`ContainingBlock`] of the container into which this [`PlacementState`] is laying out
    /// fragments. This is used to convert between physical and logical geometry.
    containing_block: &'container ContainingBlock<'container>,
}

struct BlockBoundaryMetrics {
    current_page_contribution: Au,
    fresh_page_contribution: Au,
}

impl<'container> PlacementState<'container> {
    fn new(
        collapsible_with_parent_start_margin: CollapsibleWithParentStartMargin,
        containing_block: &'container ContainingBlock<'container>,
    ) -> PlacementState<'container> {
        let is_inline_block_context =
            containing_block.style.get_box().clone_display() == Display::InlineBlock;
        PlacementState {
            next_in_flow_margin_collapses_with_parent_start_margin:
                collapsible_with_parent_start_margin.0,
            last_in_flow_margin_collapses_with_parent_end_margin: true,
            start_margin: CollapsedMargin::zero(),
            current_margin: CollapsedMargin::zero(),
            current_block_direction_position: Au::zero(),
            inflow_baselines: Baselines::default(),
            is_inline_block_context,
            marker_block_size: None,
            containing_block,
        }
    }

    fn unplaced_content_block_start(&self, fragment: &BoxFragment) -> Option<Au> {
        let BlockLevelLayoutInfo {
            clearance,
            block_margins_collapsed_with_children: margins,
        } = fragment.block_level_layout_info.as_ref()?.as_ref();
        if clearance.is_some() || margins.collapsed_through {
            return None;
        }
        let margin = if self.next_in_flow_margin_collapses_with_parent_start_margin {
            Au::zero()
        } else {
            self.current_margin.adjoin(&margins.start).solve()
        };
        let content_offset = fragment
            .content_rect()
            .to_logical(self.containing_block)
            .start_corner
            .block;
        Some(self.current_block_direction_position + margin + content_offset)
    }

    fn block_boundary_metrics(&self, fragment: &Fragment) -> Option<BlockBoundaryMetrics> {
        let fragment = match fragment {
            Fragment::LayoutRoot(..) | Fragment::Box(..) => fragment.retrieve_box_fragment()?,
            _ => return None,
        };
        if fragment
            .base
            .flags
            .contains(FragmentFlags::IS_OUTSIDE_LIST_ITEM_MARKER)
        {
            return None;
        }

        let BlockLevelLayoutInfo {
            clearance,
            block_margins_collapsed_with_children: margins,
        } = fragment.block_level_layout_info.as_ref()?.as_ref();
        let block_size = fragment
            .border_rect()
            .size
            .to_logical(self.containing_block.style.writing_mode)
            .block +
            clearance.unwrap_or_default();
        let current_margin = self.current_margin.adjoin(&margins.start);
        let fresh_margin = CollapsedMargin::zero().adjoin(&margins.start);
        let (current_margin, fresh_margin) = if margins.collapsed_through {
            (
                current_margin.adjoin(&margins.end),
                fresh_margin.adjoin(&margins.end),
            )
        } else {
            (current_margin, fresh_margin)
        };
        Some(BlockBoundaryMetrics {
            current_page_contribution: current_margin.solve() + block_size,
            fresh_page_contribution: fresh_margin.solve() + block_size,
        })
    }

    fn start_new_fragmentainer(&mut self, block_origin: Au) {
        debug_assert!(block_origin >= self.current_block_direction_position);
        self.current_block_direction_position = block_origin;
        self.current_margin = CollapsedMargin::zero();
        self.next_in_flow_margin_collapses_with_parent_start_margin = false;
        self.last_in_flow_margin_collapses_with_parent_end_margin = true;
    }

    fn place_fragment_and_update_baseline(
        &mut self,
        fragment: &mut Fragment,
        sequential_layout_state: Option<&mut SequentialLayoutState>,
    ) {
        self.place_fragment(fragment, sequential_layout_state);

        let box_fragment = match fragment {
            Fragment::LayoutRoot(..) | Fragment::Box(..) => fragment
                .retrieve_box_fragment()
                .expect("Should be guaranteed by surrounding check"),
            _ => return,
        };

        // From <https://drafts.csswg.org/css-align-3/#baseline-export>:
        // > When finding the first/last baseline set of an inline-block, any baselines
        // > contributed by table boxes must be skipped. (This quirk is a legacy behavior from
        // > [CSS2].)
        if self.is_inline_block_context && box_fragment.is_table_wrapper() {
            return;
        }

        let box_block_offset = box_fragment
            .content_rect()
            .origin
            .to_logical(self.containing_block)
            .block;
        let box_fragment_baselines =
            box_fragment.baselines(self.containing_block.style.writing_mode);
        if let (None, Some(first)) = (self.inflow_baselines.first, box_fragment_baselines.first) {
            self.inflow_baselines.first = Some(first + box_block_offset);
        }
        if let Some(last) = box_fragment_baselines.last {
            self.inflow_baselines.last = Some(last + box_block_offset);
        }
    }

    /// Place a single [Fragment] in a block level context using the state so far and
    /// information gathered from the [Fragment] itself.
    fn place_fragment(
        &mut self,
        fragment: &mut Fragment,
        sequential_layout_state: Option<&mut SequentialLayoutState>,
    ) {
        match fragment {
            Fragment::LayoutRoot(..) | Fragment::Box(..) => {
                let fragment = fragment
                    .retrieve_box_fragment()
                    .expect("Should be guaranteed by surrounding condition");

                // If this child is a marker positioned outside of a list item, then record its
                // size, but also ensure that it doesn't advance the block position of the placment.
                // This ensures item content is placed next to the marker.
                //
                // This is a pretty big hack because it doesn't properly handle all interactions
                // between the marker and the item. For instance the marker should be positioned at
                // the baseline of list item content and the first line of the item content should
                // be at least as tall as the marker -- not the entire list item itself.
                let is_outside_marker = fragment
                    .base
                    .flags
                    .contains(FragmentFlags::IS_OUTSIDE_LIST_ITEM_MARKER);
                if is_outside_marker {
                    assert!(self.marker_block_size.is_none());
                    self.marker_block_size = Some(
                        fragment
                            .content_rect()
                            .size
                            .to_logical(self.containing_block.style.writing_mode)
                            .block,
                    );
                    return;
                }

                let BlockLevelLayoutInfo {
                    clearance,
                    block_margins_collapsed_with_children: fragment_block_margins,
                } = *fragment
                    .block_level_layout_info
                    .clone()
                    .expect("A block-level fragment should have a BlockLevelLayoutInfo.");
                let mut fragment_block_size = fragment
                    .border_rect()
                    .size
                    .to_logical(self.containing_block.style.writing_mode)
                    .block;

                // We use `last_in_flow_margin_collapses_with_parent_end_margin` to implement
                // this quote from https://drafts.csswg.org/css2/#collapsing-margins
                // > If the top and bottom margins of an element with clearance are adjoining,
                // > its margins collapse with the adjoining margins of following siblings but that
                // > resulting margin does not collapse with the bottom margin of the parent block.
                if let Some(clearance) = clearance {
                    fragment_block_size += clearance;
                    // Margins can't be adjoining if they are separated by clearance.
                    // Setting `next_in_flow_margin_collapses_with_parent_start_margin` to false
                    // prevents collapsing with the start margin of the parent, and will set
                    // `collapsed_through` to false, preventing the parent from collapsing through.
                    self.current_block_direction_position += self.current_margin.solve();
                    self.current_margin = CollapsedMargin::zero();
                    self.next_in_flow_margin_collapses_with_parent_start_margin = false;
                    if fragment_block_margins.collapsed_through {
                        self.last_in_flow_margin_collapses_with_parent_end_margin = false;
                    }
                } else if !fragment_block_margins.collapsed_through {
                    self.last_in_flow_margin_collapses_with_parent_end_margin = true;
                }

                if self.next_in_flow_margin_collapses_with_parent_start_margin {
                    debug_assert!(self.current_margin.solve().is_zero());
                    self.start_margin
                        .adjoin_assign(&fragment_block_margins.start);
                    if fragment_block_margins.collapsed_through {
                        self.start_margin.adjoin_assign(&fragment_block_margins.end);
                        return;
                    }
                    self.next_in_flow_margin_collapses_with_parent_start_margin = false;
                } else {
                    self.current_margin
                        .adjoin_assign(&fragment_block_margins.start);
                }

                fragment.base.translate_rect(
                    LogicalVec2 {
                        inline: Au::zero(),
                        block: self.current_margin.solve() + self.current_block_direction_position,
                    }
                    .to_physical_size(self.containing_block.style.writing_mode),
                );

                if fragment_block_margins.collapsed_through {
                    // `fragment_block_size` is typically zero when collapsing through,
                    // but we still need to consider it in case there is clearance.
                    self.current_block_direction_position += fragment_block_size;
                    self.current_margin
                        .adjoin_assign(&fragment_block_margins.end);
                } else {
                    self.current_block_direction_position +=
                        self.current_margin.solve() + fragment_block_size;
                    self.current_margin = fragment_block_margins.end;
                }
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(fragment) => {
                // The alignment of absolutes in block flow layout is always "start", so the size of
                // the static position rectangle does not matter.
                fragment.borrow_mut().original_static_position_rect = LogicalRect {
                    start_corner: LogicalVec2 {
                        block: (self.current_margin.solve() +
                            self.current_block_direction_position),
                        inline: Au::zero(),
                    },
                    size: LogicalVec2::zero(),
                }
                .as_physical(Some(self.containing_block));
            },
            Fragment::Float(box_fragment) => {
                let sequential_layout_state = sequential_layout_state
                    .expect("Found float fragment without SequentialLayoutState");
                let block_offset_from_containing_block_top =
                    self.current_block_direction_position + self.current_margin.solve();
                sequential_layout_state.place_float_fragment(
                    box_fragment,
                    self.containing_block,
                    self.start_margin,
                    block_offset_from_containing_block_top,
                );
            },
            Fragment::Positioning(_) => {},
            _ => unreachable!("Unexpected Fragment type encountered during flow layout"),
        }
    }

    fn finish(mut self) -> (Au, CollapsedBlockMargins, Baselines) {
        if !self.last_in_flow_margin_collapses_with_parent_end_margin {
            self.current_block_direction_position += self.current_margin.solve();
            self.current_margin = CollapsedMargin::zero();
        }
        let (total_block_size, collapsed_through) = match self.marker_block_size {
            Some(marker_block_size) => (
                self.current_block_direction_position.max(marker_block_size),
                // If this is a list item (even empty) with an outside marker, then it
                // should not collapse through.
                false,
            ),
            None => (
                self.current_block_direction_position,
                self.next_in_flow_margin_collapses_with_parent_start_margin,
            ),
        };

        (
            total_block_size,
            CollapsedBlockMargins {
                collapsed_through,
                start: self.start_margin,
                end: self.current_margin,
            },
            self.inflow_baselines,
        )
    }
}

pub(crate) struct IndependentFloatOrAtomicLayoutResult {
    pub fragment: BoxFragment,
    pub baselines: Baselines,
    pub pbm_sums: LogicalSides<Au>,
}

impl IndependentFormattingContext {
    pub(crate) fn layout_float_or_atomic_inline(
        &self,
        layout_context: &LayoutContext,
        child_positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
    ) -> IndependentFloatOrAtomicLayoutResult {
        let style = self.style();
        let container_writing_mode = containing_block.style.writing_mode;
        let layout_style = self.layout_style();
        let content_box_sizes_and_pbm =
            layout_style.content_box_sizes_and_padding_border_margin(&containing_block.into());
        let pbm = &content_box_sizes_and_pbm.pbm;
        let margin = pbm.margin.auto_is(Au::zero);
        let pbm_sums = pbm.padding + pbm.border + margin;
        let preferred_aspect_ratio = self.preferred_aspect_ratio(&pbm.padding_border_sums);
        let is_table = self.is_table();

        let available_inline_size =
            Au::zero().max(containing_block.size.inline - pbm_sums.inline_sum());
        let available_block_size = containing_block
            .size
            .block
            .to_definite()
            .map(|block_size| Au::zero().max(block_size - pbm_sums.block_sum()));

        let tentative_block_content_size =
            self.tentative_block_content_size(preferred_aspect_ratio, available_inline_size);
        let tentative_block_size = if let Some(block_content_size) = tentative_block_content_size {
            SizeConstraint::Definite(content_box_sizes_and_pbm.content_box_sizes.block.resolve(
                Direction::Block,
                Size::FitContent,
                Au::zero,
                available_block_size,
                || block_content_size,
                is_table,
            ))
        } else {
            content_box_sizes_and_pbm
                .content_box_sizes
                .block
                .resolve_extrinsic(Size::FitContent, Au::zero(), available_block_size)
        };

        let get_content_size = || {
            let constraint_space =
                ConstraintSpace::new(tentative_block_size, style, preferred_aspect_ratio);
            self.inline_content_sizes(layout_context, &constraint_space)
                .sizes
        };

        let inline_size = content_box_sizes_and_pbm.content_box_sizes.inline.resolve(
            Direction::Inline,
            Size::FitContent,
            Au::zero,
            Some(available_inline_size),
            get_content_size,
            is_table,
        );

        let containing_block_for_children = ContainingBlock {
            size: ContainingBlockSize {
                inline: inline_size,
                block: tentative_block_size,
            },
            style,
        };
        assert_eq!(
            container_writing_mode.is_horizontal(),
            style.writing_mode.is_horizontal(),
            "Mixed horizontal and vertical writing modes are not supported yet"
        );

        let lazy_block_size = LazySize::new(
            &content_box_sizes_and_pbm.content_box_sizes.block,
            Direction::Block,
            Size::FitContent,
            Au::zero,
            available_block_size,
            is_table,
        );

        let IndependentFormattingContextLayoutResult {
            content_inline_size_for_table,
            content_block_size,
            fragments,
            baselines,
            specific_layout_info,
            ..
        } = self.layout(
            layout_context,
            child_positioning_context,
            &containing_block_for_children,
            containing_block,
            preferred_aspect_ratio,
            &lazy_block_size,
        );

        let content_size = LogicalVec2 {
            inline: content_inline_size_for_table.unwrap_or(inline_size),
            block: lazy_block_size.resolve(|| content_block_size),
        }
        .to_physical_size(container_writing_mode);
        let content_rect = PhysicalRect::new(PhysicalPoint::zero(), content_size);

        let mut base_fragment_info = self.base_fragment_info();
        if content_box_sizes_and_pbm.depends_on_block_constraints {
            base_fragment_info.flags.insert(
                FragmentFlags::SIZE_DEPENDS_ON_BLOCK_CONSTRAINTS_AND_CAN_BE_CHILD_OF_FLEX_ITEM,
            );
        }

        // Floats can have clearance, but it's handled internally by the float placement logic,
        // so there's no need to store it explicitly in the fragment.
        // And atomic inlines don't have clearance.
        let fragment = BoxFragment::new(
            base_fragment_info,
            style.clone(),
            fragments,
            content_rect,
            pbm.padding.to_physical(container_writing_mode),
            pbm.border.to_physical(container_writing_mode),
            margin.to_physical(container_writing_mode),
            specific_layout_info,
        );

        IndependentFloatOrAtomicLayoutResult {
            fragment,
            baselines,
            pbm_sums,
        }
    }
}
