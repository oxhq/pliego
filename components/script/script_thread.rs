/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The script thread is the thread that owns the DOM in memory, runs JavaScript, and triggers
//! layout. It's in charge of processing events for all same-origin pages in a frame
//! tree, and manages the entire lifetime of pages in the frame tree from initial request to
//! teardown.
//!
//! Page loads follow a two-step process. When a request for a new page load is received, the
//! network request is initiated and the relevant data pertaining to the new page is stashed.
//! While the non-blocking request is ongoing, the script thread is free to process further events,
//! noting when they pertain to ongoing loads (such as resizes/viewport adjustments). When the
//! initial response is received for an ongoing load, the second phase starts - the frame tree
//! entry is created, along with the Window and Document objects, and the appropriate parser
//! takes over the response body. Once parsing is complete, the document lifecycle for loading
//! a page runs its course and the script thread returns to processing events in the main event
//! loop.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::default::Default;
use std::option::Option;
use std::rc::{Rc, Weak};
use std::result::Result;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use background_hang_monitor_api::{
    BackgroundHangMonitor, BackgroundHangMonitorExitSignal, BackgroundHangMonitorRegister,
    HangAnnotation, MonitoredComponentId, MonitoredComponentType,
};
use chrono::{DateTime, Local};
use crossbeam_channel::unbounded;
use data_url::mime::Mime;
use devtools_traits::{
    CSSError, DevtoolScriptControlMsg, DevtoolsPageInfo, NavigationState,
    ScriptToDevtoolsControlMsg, WorkerId,
};
use embedder_traits::user_contents::{UserContentManagerId, UserContents, UserScript};
use embedder_traits::{
    DocumentCaptureCommit, DocumentCaptureConsumeRequest, DocumentCaptureDocumentEpoch,
    DocumentCapturePrecondition, DocumentCapturePreconditionId, DocumentCapturePreparation,
    DocumentCaptureQuietFence, DocumentCaptureSurfaceFingerprint, DocumentProducerStability,
    DocumentSettlementSource, DocumentSettlementSourceDisposition, DocumentSettlementSourceEpoch,
    DocumentSettlementSourceSnapshot, DocumentTimeAdvanceToken, DocumentTimeAdvanceTokenId,
    DocumentTimeControlAction, DocumentTimeControlCommand, DocumentTimeControlError,
    DocumentTimeControlObservation, DocumentTimeControlRequestId, DocumentTimeControlTarget,
    DocumentTimeDocumentObservation, DocumentTimeProducerObservation, DocumentTimeReadinessBlocker,
    DocumentTrackedSourceKind, EmbedderControlId, EmbedderControlResponse, EmbedderMsg,
    FocusSequenceNumber, InputEventOutcome, JavaScriptEvaluationError, JavaScriptEvaluationId,
    MediaSessionActionType, ScriptToEmbedderChan, Theme, ViewportDetails, WebDriverScriptCommand,
    capture_blockers_internal, capture_producers_internal,
};
use encoding_rs::Encoding;
use fonts::{FontContext, SystemFontServiceProxy, WebFontLoadEvent};
use headers::{HeaderMapExt, LastModified, ReferrerPolicy as ReferrerPolicyHeader};
use http::header::REFRESH;
use hyper_serde::Serde;
use ipc_channel::router::ROUTER;
use js::context::JSContext;
use js::glue::GetWindowProxyClass;
use js::jsapi::{GCReason, JSContext as UnsafeJSContext};
use js::jsval::UndefinedValue;
use js::rust::ParentRuntime;
use js::rust::wrappers2::{JS_AddInterruptCallback, JS_GC, SetWindowProxyClass};
use layout_api::{
    FragmentType, LayoutConfig, LayoutDebugLink, LayoutDebugSnapshot, LayoutFactory, RestyleReason,
    ScriptThreadFactory, combine_id_with_fragment_type,
};
use markup5ever::{LocalName, ns};
use media::WindowGLContext;
use metrics::MAX_TASK_NS;
use net_traits::image_cache::{ImageCache, ImageCacheFactory, ImageCacheResponseMessage};
use net_traits::request::{Referrer, RequestId};
use net_traits::response::ResponseInit;
use net_traits::{
    FetchMetadata, FetchResponseMsg, Metadata, NetworkError, ResourceFetchTiming, ResourceThreads,
    ResourceTimingType,
};
use paint_api::{CrossProcessPaintApi, PinchZoomInfos, PipelineExitSource};
use percent_encoding::percent_decode;
use profile_traits::mem::{ProcessReports, ReportsChan, perform_memory_report};
use profile_traits::time::ProfilerCategory;
use profile_traits::time_profile;
use rustc_hash::{FxHashMap, FxHashSet};
use script_bindings::cell::DomRefCell;
use script_traits::{
    ConstellationInputEvent, DiscardBrowsingContext, DocumentActivity, InitialScriptState,
    NewPipelineInfo, Painter, ProgressiveWebMetricType, ScriptThreadMessage,
    UpdatePipelineIdReason,
};
use serde::Serialize;
use servo_arc::Arc as ServoArc;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::generic_channel::{GenericCallback, GenericSender};
use servo_base::id::{
    BrowsingContextId, HistoryStateId, PipelineId, PipelineNamespace, ScriptEventLoopId, WebViewId,
};
use servo_base::{Epoch, generic_channel};
use servo_canvas_traits::webgl::WebGLPipeline;
use servo_config::opts::{self, DiagnosticsLoggingOption};
use servo_config::{pref, prefs};
use servo_constellation_traits::{
    LoadData, LoadOrigin, NavigationHistoryBehavior, PaintMetricTime, RemoteFocusOperation,
    ScreenshotReadinessResponse, ScriptToConstellationChan, ScriptToConstellationMessage,
    ScrollStateUpdate, StructuredSerializedData, TargetSnapshotParams, TraversalDirection,
    WindowSizeType,
};
use servo_url::{ImmutableOrigin, MutableOrigin, OriginSnapshot, ServoUrl};
use storage_traits::StorageThreads;
use storage_traits::webstorage_thread::WebStorageType;
use style::context::QuirksMode;
use style::error_reporting::RustLogReporter;
use style::media_queries::MediaList;
use style::shared_lock::SharedRwLock;
use style::stylesheets::{AllowImportRules, DocumentStyleSheet, Origin, Stylesheet};
use style::thread_state::{self, ThreadState};
use stylo_atoms::Atom;
use timers::{
    DocumentClock, DocumentClockError, DocumentClockId, DocumentExecutionLedger,
    DocumentProducerCheckpoint, DocumentProducerFence, DocumentProducerFenceError,
    DocumentProducerFenceId, DocumentProducerObservation, DocumentProducerObserver,
    DocumentProducerSnapshot, DocumentTime, DocumentTimeSurface, TimerControlError,
    TimerDeadlineSnapshot, TimerEventRequest, TimerId, TimerScheduler,
};
use url::Position;
#[cfg(feature = "webgpu")]
use webgpu_traits::{WebGPUDevice, WebGPUMsg};

use crate::devtools::DevtoolsState;
use crate::document_collection::DocumentCollection;
use crate::document_loader::DocumentLoader;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::{
    DocumentMethods, DocumentReadyState,
};
use crate::dom::bindings::codegen::Bindings::NavigatorBinding::NavigatorMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::conversions::{
    ConversionResult, FromJSValConvertible, StringificationBehavior,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::csp::{CspReporting, GlobalCspReporting, Violation};
use crate::dom::customelementregistry::{
    CallbackReaction, CustomElementDefinition, CustomElementReactionStack,
};
use crate::dom::document::focus::FocusableArea;
use crate::dom::document::{
    Document, DocumentSource, HasBrowsingContext, IsHTMLDocument, RenderingUpdateReason,
};
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlanchorelement::HTMLAnchorElement;
use crate::dom::html::htmliframeelement::{HTMLIFrameElement, IframeContext, ProcessingMode};
use crate::dom::node::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::servoparser::{ParserContext, ServoParser};
use crate::dom::types::DebuggerGlobalScope;
#[cfg(feature = "webgpu")]
use crate::dom::webgpu::identityhub::IdentityHub;
use crate::dom::window::Window;
use crate::dom::windowproxy::{CreatorBrowsingContextInfo, WindowProxy};
use crate::dom::worklet::WorkletThreadPool;
use crate::dom::workletglobalscope::WorkletGlobalScopeInit;
use crate::fetch::FetchCanceller;
use crate::messaging::{
    CommonScriptMsg, MainThreadScriptMsg, MixedMessage, ScriptEventLoopSender,
    ScriptThreadReceivers, ScriptThreadSenders,
};
use crate::microtask::{Microtask, MicrotaskCheckpointResult, MicrotaskQueue};
use crate::mime::{APPLICATION, CHARSET, MimeExt, TEXT, XML};
use crate::navigation::{InProgressLoad, NavigationListener};
use crate::network_listener::{FetchResponseListener, submit_timing};
use crate::producer_fence::DocumentProducerEnvelope;
use crate::realms::enter_auto_realm;
use crate::script_mutation_observers::ScriptMutationObservers;
use crate::script_runtime::{
    IntroductionType, Runtime, ScriptThreadEventCategory, ThreadSafeJSContext, get_reports,
};
use crate::script_window_proxies::ScriptWindowProxies;
use crate::svg_font::SvgFontResolver;
use crate::task_queue::TaskQueue;
use crate::webdriver_handlers::jsval_to_webdriver;
use crate::{devtools, webdriver_handlers};

thread_local!(static SCRIPT_THREAD_ROOT: Cell<Option<*const ScriptThread>> = const { Cell::new(None) });

fn with_optional_script_thread<R>(f: impl FnOnce(Option<&ScriptThread>) -> R) -> R {
    SCRIPT_THREAD_ROOT.with(|root| {
        f(root
            .get()
            .and_then(|script_thread| unsafe { script_thread.as_ref() }))
    })
}

pub(crate) fn with_script_thread<R: Default>(f: impl FnOnce(&ScriptThread) -> R) -> R {
    with_optional_script_thread(|script_thread| script_thread.map(f).unwrap_or_default())
}

// We borrow the incomplete parser contexts mutably during parsing,
// which is fine except that parsing can trigger evaluation,
// which can trigger GC, and so we can end up tracing the script
// thread during parsing. For this reason, we don't trace the
// incomplete parser contexts during GC.
pub(crate) struct IncompleteParserContexts(RefCell<Vec<(PipelineId, ParserContext)>>);

unsafe_no_jsmanaged_fields!(TaskQueue<MainThreadScriptMsg>);

type NodeIdSet = HashSet<String>;

struct ControlledDocumentTimeRequest {
    request_id: DocumentTimeControlRequestId,
    target: DocumentTimeControlTarget,
    command: DocumentTimeControlCommand,
}

const CONTROLLED_INPUT_BATCH_LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ControlledInputBatch {
    saturated: bool,
    ordinary_events: u64,
}

#[derive(Default)]
struct ControlledDocumentTimeState {
    input_revision: u64,
    input_revision_overflowed: bool,
    next_advance_token_id: u64,
    issued_advance_token: Option<DocumentTimeAdvanceToken>,
    next_capture_precondition_id: u64,
    issued_capture_precondition: Option<DocumentCapturePrecondition>,
    capture_quiet_state: ControlledCaptureQuietState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ControlledCaptureRevision {
    target: DocumentTimeControlTarget,
    clock_id: DocumentClockId,
    now: DocumentTime,
    input_revision: u64,
    pending_events: u64,
    input_batch_saturated: bool,
    producer_fence_id: DocumentProducerFenceId,
    producer_snapshot: DocumentProducerSnapshot,
    documents: Vec<DocumentTimeDocumentObservation>,
    execution: Option<timers::DocumentExecutionObservation>,
    next_deadline: Option<TimerDeadlineSnapshot>,
    sources: Vec<DocumentSettlementSource>,
}

#[derive(Default)]
struct ControlledCaptureQuietState {
    source_epoch: u64,
    source_epoch_initialized: bool,
    source_epoch_overflowed: bool,
    last_sources: Option<Vec<DocumentSettlementSource>>,
    quiet_fence: DocumentCaptureQuietFence<ControlledCaptureRevision>,
}

impl ControlledCaptureQuietState {
    fn observe(
        &mut self,
        checkpoint: DocumentProducerCheckpoint,
        revision: ControlledCaptureRevision,
        mechanically_qualified: bool,
    ) -> Result<(DocumentSettlementSourceSnapshot, bool), DocumentTimeControlError> {
        if self.source_epoch_overflowed {
            self.quiet_fence.invalidate_revision();
            return Err(DocumentTimeControlError::CaptureSourceEpochOverflow);
        }

        if self.last_sources.as_ref() != Some(&revision.sources) {
            // A source change invalidates the retained quiet revision before the fallible epoch
            // increment. Otherwise an overflow could return early while leaving the prior source
            // generation qualified.
            self.quiet_fence.invalidate_revision();
            if self.source_epoch_initialized {
                let Some(source_epoch) = self.source_epoch.checked_add(1) else {
                    self.source_epoch_overflowed = true;
                    return Err(DocumentTimeControlError::CaptureSourceEpochOverflow);
                };
                self.source_epoch = source_epoch;
            } else {
                self.source_epoch_initialized = true;
            }
            self.last_sources = Some(revision.sources.clone());
        }

        let quiet_checkpoints_qualified =
            self.quiet_fence
                .observe(checkpoint, revision.clone(), mechanically_qualified);
        Ok((
            DocumentSettlementSourceSnapshot::new_internal(
                DocumentSettlementSourceEpoch::new(self.source_epoch),
                revision.sources,
            ),
            quiet_checkpoints_qualified,
        ))
    }

    fn invalidate(&mut self) {
        // Navigation/candidate invalidation cannot make an exhausted source-epoch domain usable
        // again; `source_epoch_overflowed` remains sticky for this ScriptThread.
        self.quiet_fence.invalidate_revision();
    }

    fn retained_source_epoch(
        &self,
    ) -> Result<DocumentSettlementSourceEpoch, DocumentTimeControlError> {
        if self.source_epoch_overflowed {
            return Err(DocumentTimeControlError::CaptureSourceEpochOverflow);
        }
        if !self.source_epoch_initialized {
            return Err(DocumentTimeControlError::CaptureStateChanged);
        }
        Ok(DocumentSettlementSourceEpoch::new(self.source_epoch))
    }

    fn exact_revision_remains_qualified(&self, revision: &ControlledCaptureRevision) -> bool {
        self.last_sources.as_ref() == Some(&revision.sources) &&
            self.quiet_fence.is_qualified(revision)
    }
}

fn capture_revision_is_mechanically_qualified(revision: &ControlledCaptureRevision) -> bool {
    revision.target.fully_active_pipelines.len() == 1 &&
        revision.pending_events == 0 &&
        !revision.input_batch_saturated &&
        revision.producer_snapshot.is_empty() &&
        revision
            .execution
            .is_some_and(|execution| execution.terminal.is_none()) &&
        revision.next_deadline.is_none() &&
        revision.documents.len() == 1 &&
        revision.documents.iter().all(|document| {
            document.script_rendering_epoch.is_some() && document.readiness_blockers.is_empty()
        }) &&
        revision
            .sources
            .iter()
            .all(|source| source.disposition() == DocumentSettlementSourceDisposition::Inert)
}

impl ControlledDocumentTimeState {
    fn record_ordinary_inputs(&mut self, count: u64) {
        if self.input_revision_overflowed {
            return;
        }
        let Some(revision) = self.input_revision.checked_add(count) else {
            self.input_revision_overflowed = true;
            return;
        };
        self.input_revision = revision;
    }

    fn input_revision(&self) -> Result<u64, DocumentTimeControlError> {
        if self.input_revision_overflowed {
            Err(DocumentTimeControlError::InputRevisionOverflow)
        } else {
            Ok(self.input_revision)
        }
    }

    fn clear_advance_token(&mut self) {
        self.issued_advance_token = None;
    }

    #[allow(clippy::too_many_arguments)]
    fn restore_advance_token_for_preparation(
        &mut self,
        retained: Option<DocumentTimeAdvanceToken>,
        target: &DocumentTimeControlTarget,
        clock: &DocumentClock,
        now: DocumentTime,
        deadline: Option<TimerDeadlineSnapshot>,
        input_revision: u64,
        pending_events: u64,
        input_batch_saturated: bool,
        producers: DocumentTimeProducerObservation,
    ) -> Option<DocumentTimeAdvanceToken> {
        let retained = retained.filter(|token| {
            let expected_producers = token.producers();
            token.target() == target &&
                token.clock_id() == clock.id() &&
                token.now() == now &&
                Some(token.deadline()) == deadline &&
                token.input_revision() == input_revision &&
                token.pending_events() == pending_events &&
                token.input_batch_saturated() == input_batch_saturated &&
                expected_producers.fence_id == producers.fence_id &&
                expected_producers.checkpoint == producers.checkpoint &&
                expected_producers.snapshot == producers.snapshot &&
                expected_producers.stability == DocumentProducerStability::StableEmpty
        });
        if let Some(retained) = retained {
            self.issued_advance_token = Some(retained.clone());
            return Some(retained);
        }
        self.clear_advance_token();
        None
    }

    fn invalidate_capture_precondition(&mut self) {
        self.issued_capture_precondition = None;
    }

    fn invalidate_capture_authority(&mut self) {
        self.invalidate_capture_precondition();
        self.capture_quiet_state.invalidate();
    }

    #[allow(clippy::too_many_arguments)]
    fn issue_capture_precondition(
        &mut self,
        target: &DocumentTimeControlTarget,
        clock: &DocumentClock,
        now: DocumentTime,
        input_revision: u64,
        pending_events: u64,
        input_batch_saturated: bool,
        producers: DocumentTimeProducerObservation,
        execution: timers::DocumentExecutionObservation,
        next_deadline: Option<TimerDeadlineSnapshot>,
        sources: DocumentSettlementSourceSnapshot,
        documents: Vec<DocumentCaptureDocumentEpoch>,
        surface: DocumentCaptureSurfaceFingerprint,
    ) -> Result<DocumentCapturePrecondition, DocumentTimeControlError> {
        let next = self
            .next_capture_precondition_id
            .checked_add(1)
            .ok_or(DocumentTimeControlError::CapturePreconditionSequenceOverflow)?;
        let precondition = DocumentCapturePrecondition::new_internal(
            DocumentCapturePreconditionId::new(self.next_capture_precondition_id),
            target.clone(),
            clock.id(),
            now,
            input_revision,
            pending_events,
            input_batch_saturated,
            producers,
            execution,
            next_deadline,
            sources,
            documents,
            surface,
        );
        self.next_capture_precondition_id = next;
        self.issued_capture_precondition = Some(precondition.clone());
        Ok(precondition)
    }

    fn validate_capture_precondition(
        &mut self,
        observed: &DocumentCapturePrecondition,
    ) -> Result<(), DocumentTimeControlError> {
        let Some(expected) = self.issued_capture_precondition.as_ref() else {
            return Err(DocumentTimeControlError::CapturePreconditionUnavailable {
                observed: observed.id(),
            });
        };
        if expected != observed {
            let expected_id = expected.id();
            self.invalidate_capture_precondition();
            return Err(DocumentTimeControlError::StaleCapturePrecondition {
                expected: expected_id,
                observed: observed.id(),
            });
        }
        Ok(())
    }

    fn consume_capture_precondition(
        &mut self,
        observed: &DocumentCapturePrecondition,
    ) -> Result<(), DocumentTimeControlError> {
        self.validate_capture_precondition(observed)?;
        self.issued_capture_precondition.take();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn issue_advance_token(
        &mut self,
        target: &DocumentTimeControlTarget,
        clock: &DocumentClock,
        now: DocumentTime,
        deadline: TimerDeadlineSnapshot,
        pending_events: u64,
        input_batch_saturated: bool,
        producers: DocumentTimeProducerObservation,
    ) -> Result<DocumentTimeAdvanceToken, DocumentTimeControlError> {
        // A successful activation always admits one TimerFired turn. Refuse to issue a token if
        // that causal event could not be represented without wrapping the input revision.
        self.input_revision()?
            .checked_add(1)
            .ok_or(DocumentTimeControlError::InputRevisionOverflow)?;
        let next = self
            .next_advance_token_id
            .checked_add(1)
            .ok_or(DocumentTimeControlError::AdvanceTokenSequenceOverflow)?;
        let token = DocumentTimeAdvanceToken::new_internal(
            DocumentTimeAdvanceTokenId::new(self.next_advance_token_id),
            target.clone(),
            clock.id(),
            now,
            deadline,
            self.input_revision,
            pending_events,
            input_batch_saturated,
            producers,
        );
        self.next_advance_token_id = next;
        self.issued_advance_token = Some(token.clone());
        Ok(token)
    }

    fn consume_advance_token(
        &mut self,
        observed: &DocumentTimeAdvanceToken,
    ) -> Result<(), DocumentTimeControlError> {
        let Some(expected) = self.issued_advance_token.take() else {
            return Err(DocumentTimeControlError::AdvanceTokenUnavailable {
                observed: observed.id(),
            });
        };
        if expected != *observed {
            return Err(DocumentTimeControlError::StaleAdvanceToken {
                expected: expected.id(),
                observed: observed.id(),
            });
        }
        Ok(())
    }
}

#[derive(Default)]
struct ControlledDocumentProducerObserver {
    target: Option<DocumentTimeControlTarget>,
    observer: DocumentProducerObserver,
    last_checkpoint: Option<DocumentProducerCheckpoint>,
    last_execution: Option<timers::DocumentExecutionObservation>,
}

impl ControlledDocumentProducerObserver {
    fn invalidate(&mut self) {
        self.target = None;
        self.observer = DocumentProducerObserver::default();
        self.last_execution = None;
    }

    fn observe_with(
        &mut self,
        target: &DocumentTimeControlTarget,
        checkpoint: DocumentProducerCheckpoint,
        execution: Option<timers::DocumentExecutionObservation>,
        observe: impl FnOnce(
            &mut DocumentProducerObserver,
        ) -> Result<DocumentProducerObservation, DocumentProducerFenceError>,
    ) -> Result<DocumentProducerObservation, DocumentProducerFenceError> {
        if self.target.as_ref() != Some(target) {
            self.target = Some(target.clone());
            self.observer = DocumentProducerObserver::default();
            self.last_execution = execution;
        } else if execution.is_some() && self.last_execution != execution {
            // Producer watermarks alone cannot qualify a task/microtask/render/mutation that did
            // not acquire a producer ticket. With an execution ledger enabled, any exact counter
            // or terminal change invalidates the previous empty candidate.
            self.observer = DocumentProducerObserver::default();
            self.last_execution = execution;
        }
        if let Some(previous) = self.last_checkpoint &&
            checkpoint <= previous
        {
            return Err(DocumentProducerFenceError::StaleCheckpoint {
                previous,
                observed: checkpoint,
            });
        }
        let result = observe(&mut self.observer);
        if result.is_ok() {
            self.last_checkpoint = Some(checkpoint);
            if execution.is_some() {
                self.last_execution = execution;
            }
        }
        result
    }
}

fn enqueue_controlled_input(
    pending_events: &mut VecDeque<MixedMessage>,
    pending_requests: &mut VecDeque<ControlledDocumentTimeRequest>,
    event: MixedMessage,
) -> bool {
    match event {
        MixedMessage::FromConstellation(ScriptThreadMessage::ControlDocumentTime(
            request_id,
            target,
            command,
        )) => {
            pending_requests.push_back(ControlledDocumentTimeRequest {
                request_id,
                target,
                command,
            });
            false
        },
        event => {
            pending_events.push_back(event);
            true
        },
    }
}

fn wake_controlled_owner_after_ordinary_input(sender: &ScriptToEmbedderChan, ordinary_events: u64) {
    if ordinary_events != 0 {
        // This is a wake-only callback. It must not add an EmbedderMsg to the channel whose owner
        // is about to spin Servo.
        let _ = sender.wake();
    }
}

fn controlled_producer_state_change_notifier(
    document_clock: &DocumentClock,
    script_to_embedder_sender: &ScriptToEmbedderChan,
) -> Option<Arc<dyn Fn() + Send + Sync>> {
    document_clock.is_controlled().then(|| {
        let script_to_embedder_sender = script_to_embedder_sender.clone();
        Arc::new(move || {
            let _ = script_to_embedder_sender.wake();
        }) as Arc<dyn Fn() + Send + Sync>
    })
}

fn drain_controlled_input_batch(
    pending_events: &mut VecDeque<MixedMessage>,
    pending_requests: &mut VecDeque<ControlledDocumentTimeRequest>,
    input: &mut impl Iterator<Item = MixedMessage>,
) -> ControlledInputBatch {
    let mut ordinary_events = 0;
    for _ in 0..CONTROLLED_INPUT_BATCH_LIMIT {
        let Some(event) = input.next() else {
            return ControlledInputBatch {
                saturated: false,
                ordinary_events,
            };
        };
        if enqueue_controlled_input(pending_events, pending_requests, event) {
            ordinary_events += 1;
        }
    }
    ControlledInputBatch {
        saturated: true,
        ordinary_events,
    }
}

const fn command_requires_exact_target_before_action(command: &DocumentTimeControlCommand) -> bool {
    !matches!(command, DocumentTimeControlCommand::DriveOneTurn)
}

fn begin_controlled_document_time_command(
    state: &mut ControlledDocumentTimeState,
    command: &DocumentTimeControlCommand,
) {
    // Every command except the single-use consumer supersedes issued capture authority.
    // ConsumeCapture must retain the candidate until its own final producer-fence linearization
    // point; every failure in that path invalidates it explicitly.
    if !matches!(command, DocumentTimeControlCommand::ConsumeCapture(_)) {
        state.invalidate_capture_precondition();
    }
    if !matches!(
        command,
        DocumentTimeControlCommand::AdvanceTo(_) | DocumentTimeControlCommand::PrepareCapture(_)
    ) {
        state.clear_advance_token();
    }
}

fn validate_capture_consume_request(
    request: &DocumentCaptureConsumeRequest,
    target: &DocumentTimeControlTarget,
) -> Result<(PipelineId, Epoch), DocumentTimeControlError> {
    let precondition = request.precondition();
    let ticket = request.ticket();
    let [document] = precondition.documents() else {
        return Err(DocumentTimeControlError::CapturePresentationMismatch);
    };
    if precondition.target() != target ||
        ticket.target() != target ||
        ticket.candidate_id() != precondition.id() ||
        ticket.pipeline_id() != document.pipeline_id ||
        ticket.script_rendering_epoch() != document.script_rendering_epoch ||
        ticket.surface() != precondition.surface() ||
        target.fully_active_pipelines.as_slice() != [document.pipeline_id] ||
        !target.pipelines.contains(&document.pipeline_id) ||
        precondition.surface().validate().is_err()
    {
        return Err(DocumentTimeControlError::CapturePresentationMismatch);
    }
    Ok((document.pipeline_id, document.script_rendering_epoch))
}

fn validate_capture_layout_epoch(
    expected: Epoch,
    observed: u32,
) -> Result<Epoch, DocumentTimeControlError> {
    let observed = Epoch(observed);
    if observed != expected {
        return Err(DocumentTimeControlError::CaptureLayoutEpochMismatch { expected, observed });
    }
    Ok(observed)
}

fn controlled_advance_execution_guard(
    ledger: Option<&DocumentExecutionLedger>,
    requested: DocumentTime,
) -> Result<Option<timers::DocumentExecutionActiveGuard<'_>>, DocumentTimeControlError> {
    ledger
        .map(|ledger| ledger.active_guard_for_time(requested))
        .transpose()
        .map_err(DocumentTimeControlError::ExecutionTerminated)
}

fn controlled_advance_is_qualified(
    execution_terminal: bool,
    pending_events: u64,
    input_batch_saturated: bool,
    producers: DocumentTimeProducerObservation,
) -> bool {
    !execution_terminal &&
        pending_events == 0 &&
        !input_batch_saturated &&
        producers.snapshot.is_empty() &&
        producers.stability == DocumentProducerStability::StableEmpty
}

fn controlled_document_time_now(
    clock: &DocumentClock,
) -> Result<DocumentTime, DocumentTimeControlError> {
    if let Some(error) = clock.terminal_error() {
        return Err(DocumentTimeControlError::Clock(error));
    }
    clock.try_now().map_err(DocumentTimeControlError::Clock)
}

#[allow(clippy::too_many_arguments)]
fn validate_conditional_advance_state(
    token: &DocumentTimeAdvanceToken,
    target: &DocumentTimeControlTarget,
    clock: &DocumentClock,
    input_revision: u64,
    pending_events: u64,
    input_batch_saturated: bool,
    producer_fence: &DocumentProducerFence,
    producer_checkpoint: DocumentProducerCheckpoint,
    producer_snapshot: DocumentProducerSnapshot,
) -> Result<(), DocumentTimeControlError> {
    if token.target() != target {
        return Err(DocumentTimeControlError::TargetChanged {
            expected: Box::new(token.target().clone()),
            observed: Some(Box::new(target.clone())),
        });
    }
    if input_revision != token.input_revision() ||
        pending_events != token.pending_events() ||
        input_batch_saturated != token.input_batch_saturated()
    {
        return Err(DocumentTimeControlError::AdvanceInputChanged {
            expected_revision: token.input_revision(),
            observed_revision: input_revision,
            pending_events,
            input_batch_saturated,
        });
    }

    let observed_now = controlled_document_time_now(clock)?;
    if clock.id() != token.clock_id() || observed_now != token.now() {
        return Err(DocumentTimeControlError::AdvanceClockChanged {
            expected_id: token.clock_id(),
            observed_id: clock.id(),
            expected_now: token.now(),
            observed_now,
        });
    }

    let expected_producers = token.producers();
    let observed_producers = DocumentTimeProducerObservation {
        fence_id: producer_fence.id(),
        checkpoint: producer_checkpoint,
        snapshot: producer_snapshot,
        stability: DocumentProducerStability::UnchangedCheckpoint,
    };
    if expected_producers.fence_id != observed_producers.fence_id ||
        expected_producers.checkpoint != observed_producers.checkpoint ||
        expected_producers.snapshot != observed_producers.snapshot ||
        expected_producers.stability != DocumentProducerStability::StableEmpty
    {
        return Err(DocumentTimeControlError::AdvanceProducerChanged {
            expected: Box::new(expected_producers),
            observed: Box::new(observed_producers),
        });
    }
    Ok(())
}

fn take_controlled_lifecycle_event(
    pending_events: &mut VecDeque<MixedMessage>,
) -> Option<MixedMessage> {
    let lifecycle_index = pending_events.iter().position(|event| {
        matches!(
            event,
            MixedMessage::FromConstellation(
                ScriptThreadMessage::ExitPipeline(..) | ScriptThreadMessage::ExitScriptThread
            )
        )
    })?;
    pending_events.remove(lifecycle_index)
}

fn is_controlled_lifecycle_event(event: &MixedMessage) -> bool {
    matches!(
        event,
        MixedMessage::FromConstellation(
            ScriptThreadMessage::ExitPipeline(..) | ScriptThreadMessage::ExitScriptThread
        )
    )
}

fn take_controlled_turn(pending_events: &mut VecDeque<MixedMessage>) -> (MixedMessage, bool) {
    match pending_events.pop_front() {
        Some(event) => (event, false),
        None => (MixedMessage::FromScript(MainThreadScriptMsg::WakeUp), true),
    }
}

fn controlled_event_consumes_ordinary_task_budget(event: &MixedMessage) -> bool {
    // These messages only pump the existing event-loop tail in controlled mode. TaskQueue emits
    // Inactive while retaining a task and WakeUp while promoting throttled work; neither executes
    // that retained task. TimerFired follows scheduler activation, which separately enqueues the
    // actual timer task. Host animation ticks are ignored by a controlled document clock.
    !matches!(
        event,
        MixedMessage::TimerFired |
            MixedMessage::FromScript(MainThreadScriptMsg::Inactive | MainThreadScriptMsg::WakeUp) |
            MixedMessage::FromConstellation(ScriptThreadMessage::TickAllAnimations(_))
    )
}

fn advance_document_producer_checkpoint_after_microtasks(
    checkpoint: &Cell<DocumentProducerCheckpoint>,
    result: MicrotaskCheckpointResult,
) {
    if result != MicrotaskCheckpointResult::Completed {
        return;
    }
    checkpoint.set(
        checkpoint
            .get()
            .checked_next()
            .expect("document producer checkpoint sequence exhausted"),
    );
}

#[derive(Serialize)]
struct LayoutDebugSnapshotWithLinks<'a> {
    #[serde(flatten)]
    snapshot: &'a LayoutDebugSnapshot,
    links: &'a [LayoutDebugLink],
    author_semantics: LayoutDebugAuthorSemantics,
}

// Private retained transport only: node ordinals are stable logical IDs, while
// fragment tags are capture-local joins and must never enter public semantics.
#[derive(Serialize)]
struct LayoutDebugAuthorSemantics {
    version: u32,
    title: String,
    language: String,
    nodes: Vec<LayoutDebugSemanticNode>,
    decorative_images: Vec<u64>,
    unsupported: Vec<&'static str>,
}
#[derive(Serialize)]
struct LayoutDebugSemanticNode {
    id: u32,
    parent: Option<u32>,
    role: &'static str,
    level: u8,
    alt: Option<String>,
    target: Option<String>,
    numbering: Option<String>,
    scope: Option<String>,
    author_id: Option<String>,
    headers: Vec<String>,
    row_span: u32,
    col_span: u32,
    group: u32,
    items: Vec<LayoutDebugSemanticItem>,
}
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum LayoutDebugSemanticItem {
    Child {
        id: u32,
    },
    Source {
        tag_id: u64,
        source_kind: &'static str,
    },
}
fn push_author_node(
    nodes: &mut Vec<LayoutDebugSemanticNode>,
    parent: Option<u32>,
    role: &'static str,
) -> u32 {
    let id = nodes.len() as u32;
    nodes.push(LayoutDebugSemanticNode {
        id,
        parent,
        role,
        level: 0,
        alt: None,
        target: None,
        numbering: None,
        scope: None,
        author_id: None,
        headers: vec![],
        row_span: 1,
        col_span: 1,
        group: 0,
        items: vec![],
    });
    if let Some(parent) = parent {
        nodes[parent as usize]
            .items
            .push(LayoutDebugSemanticItem::Child { id });
    }
    id
}

fn has_unsupported_author_semantics(element: &Element, inspected: &mut usize) -> bool {
    for attribute in element.attrs().borrow().iter() {
        *inspected += 1;
        if *inspected > 262_144 || attribute.name().len() > 8_192 {
            return true;
        }
        if has_unsupported_semantic_attribute(attribute.name().as_ref()) {
            return true;
        }
    }
    false
}

fn has_unsupported_semantic_attribute(name: &str) -> bool {
    // Initial H/P content permits only neutral styling/identity and inherited
    // language. Other author attributes need an explicit semantic adapter.
    !(matches!(name, "class" | "id" | "style" | "lang") || name.starts_with("data-"))
}

#[cfg(test)]
mod author_semantic_override_tests {
    use super::has_unsupported_semantic_attribute;

    #[test]
    fn author_accessibility_overrides_cannot_be_dropped() {
        for name in [
            "aria-label",
            "aria-labelledby",
            "aria-describedby",
            "aria-level",
            "aria-owns",
            "aria-any-future-name",
            "role",
            "aria-hidden",
            "dir",
            "inert",
            "hidden",
            "contenteditable",
            "tabindex",
        ] {
            assert!(has_unsupported_semantic_attribute(name), "{name}");
        }
        for name in ["class", "id", "style", "lang", "data-test"] {
            assert!(!has_unsupported_semantic_attribute(name), "{name}");
        }
    }
}

// These compatibility attributes have existing browser layout/decoding behavior;
// they do not create PDF roles or table associations.
fn retained_html_utf8_content_type(http_equiv: &str, content: Option<&str>) -> bool {
    if !http_equiv.trim().eq_ignore_ascii_case("content-type") { return false; }
    let Some(content) = content.filter(|value| value.len() <= 8192) else { return false; };
    let mut parts=content.split(';');
    if !parts.next().is_some_and(|value|value.trim().eq_ignore_ascii_case("text/html")) { return false; }
    let Some(parameter)=parts.next() else { return false; };
    let Some((name,value))=parameter.split_once('=') else { return false; };
    name.trim().eq_ignore_ascii_case("charset") &&
        matches!(value.trim().to_ascii_lowercase().as_str(), "utf-8" | "\"utf-8\"" | "'utf-8'") && parts.next().is_none()
}

fn retained_cell_width(value: &str) -> bool {
    if value.len() > 128 { return false; }
    let value=value.trim();
    let (number,maximum)=match value.strip_suffix('%') {Some(number)=>(number,100.0),None=>(value,1_000_000.0)};
    !number.is_empty() && number.bytes().all(|byte|byte.is_ascii_digit() || byte==b'.') &&
        number.parse::<f64>().is_ok_and(|number|number.is_finite() && number>0.0 && number<=maximum)
}

#[cfg(test)]
mod retained_compatibility_attribute_tests {
    use super::{retained_cell_width,retained_html_utf8_content_type};
    #[test]
    fn content_type_compatibility_does_not_admit_other_pragmas() {
        for content in ["text/html; charset=utf-8","TEXT/HTML; CHARSET=\"UTF-8\"","text/html;charset='utf-8'"] {
            assert!(retained_html_utf8_content_type("Content-Type",Some(content)));
        }
        for (pragma,content) in [("refresh","0;url=https://example.test"),("content-security-policy","default-src none"),("Content-Type","text/plain;charset=utf-8"),("Content-Type","text/html;charset=windows-1252"),("Content-Type","text/html;charset=utf-8;foo=bar"),("Content-Type","text/html")] {
            assert!(!retained_html_utf8_content_type(pragma,Some(content)));
        }
        assert!(!retained_html_utf8_content_type("Content-Type",None));
    }
    #[test]
    fn cell_width_accepts_retained_invoice_percentages_without_role_inference() {
        for width in ["70%","48.5%","3%","128"," 12.5 "] { assert!(retained_cell_width(width)); }
        for width in ["","0","101%","-1","NaN","inf","10px","1e2","+12","1;role=presentation"] { assert!(!retained_cell_width(width)); }
    }
}

fn retained_author_semantics(
    document: &Document,
    fragment_tags: &FxHashSet<u64>,
) -> LayoutDebugAuthorSemantics {
    let mut result = LayoutDebugAuthorSemantics {
        version: 2,
        title: document.Title().to_string(),
        language: document
            .GetDocumentElement()
            .and_then(|element| element.get_attribute_string_value(&LocalName::from("lang")))
            .unwrap_or_default(),
        nodes: vec![],
        decorative_images: vec![],
        unsupported: vec![],
    };
    if result.title.len() > 8192 || result.language.len() > 63 {
        result.title.clear();
        result.language.clear();
        result.unsupported.push("semantic metadata budget");
        return result;
    }
    let mut inspected = 0usize;
    let mut metadata_bytes = result.title.len() + result.language.len();
    let mut owners = FxHashMap::<usize, u32>::default();
    let mut row_groups = FxHashMap::<usize, u32>::default();
    let mut next_group = FxHashMap::<u32, u32>::default();
    let mut all_ids = FxHashSet::default();
    let mut suppressed = FxHashSet::default();
    let mut link_tags = Vec::new();
    let mut thead_groups = FxHashSet::default();
    let mut auto_headers = FxHashSet::default();
    let mut explicit_header_attributes = FxHashSet::default();
    let mut presentation_tables = FxHashSet::default();
    for node in document
        .upcast::<Node>()
        .traverse_preorder(ShadowIncluding::Yes)
    {
        inspected += 1;
        if inspected > 262144 || result.nodes.len() + 3 > 16384 {
            result.unsupported.push("semantic DOM budget");
            break;
        }
        if node.containing_shadow_root().is_some() {
            result
                .unsupported
                .push("shadow semantic order is not implemented");
            break;
        }
        let mut suppressed_here = false;
        let mut parent = None;
        let mut table = None;
        let mut group = None;
        let mut presentation_context = false;
        for (depth, ancestor) in node.ancestors().take(65).enumerate() {
            inspected += 1;
            if depth >= 64 || inspected > 262144 {
                result.unsupported.push("semantic DOM budget");
                return result;
            }
            let key = ancestor.to_opaque().id();
            if suppressed.contains(&key) {
                suppressed_here = true;
                break;
            }
            if parent.is_none() {
                parent = owners.get(&key).copied();
            }
            if group.is_none() {
                group = row_groups.get(&key).copied();
            }
            if ancestor.downcast::<Element>().is_some_and(|element| *element.namespace()==ns!(html) && element.local_name().as_ref()=="table") {
                presentation_context = presentation_tables.contains(&key);
                if let Some(id) = owners.get(&key).copied() {
                    if result.nodes[id as usize].role == "table" { table = Some(id); }
                }
                // A nested table starts an independent ownership domain, even when
                // its outer table is explicitly presentational.
                break;
            }
        }
        if suppressed_here {
            continue;
        }
        let tag = combine_id_with_fragment_type(node.to_opaque().id(), FragmentType::FragmentBody);
        let Some(element) = node.downcast::<Element>() else {
            if fragment_tags.contains(&tag) {
                if let Some(parent) = parent {
                    result.nodes[parent as usize]
                        .items
                        .push(LayoutDebugSemanticItem::Source {
                            tag_id: tag,
                            source_kind: "text",
                        });
                }
            }
            continue;
        };
        if *element.namespace() != ns!(html) {
            result
                .unsupported
                .push("non-HTML semantic source is not implemented");
            break;
        }
        let name = element.local_name().to_string();
        // Accessibility overrides are never silently flattened. Only attributes
        // implemented by this retained adapter are admitted.
        for attribute in element.attrs().borrow().iter() {
            inspected += 1;
            let attr = attribute.name();
            if inspected > 262144 || attr.len() > 8192 {
                result.unsupported.push("semantic DOM budget");
                return result;
            }
            let neutral = matches!(attr.as_ref(), "class" | "id" | "style" | "lang")
                || attr.starts_with("data-");
            let metadata = matches!(
                name.as_str(),
                "html" | "head" | "meta" | "title" | "style" | "link" | "script"
            ) && matches!(
                attr.as_ref(),
                "charset" | "name" | "content" | "rel" | "href" | "type" | "src"
            );
            let implemented = match name.as_str() {
                "img" => matches!(attr.as_ref(), "src" | "alt" | "width" | "height"),
                "a" => attr.as_ref() == "href",
                "ol" => matches!(attr.as_ref(), "start" | "reversed" | "type"),
                "li" => attr.as_ref() == "value",
                "col" | "colgroup" => attr.as_ref() == "span",
                "th" | "td" => matches!(attr.as_ref(), "headers" | "rowspan" | "colspan" | "scope" | "width"),
                "meta" => attr.as_ref() == "http-equiv",
                "table" => attr.as_ref() == "role" && element.get_attribute_string_value(&LocalName::from("role"))
                    .is_some_and(|role|matches!(role.trim().to_ascii_lowercase().as_str(),"presentation"|"none")),
                "style" | "link" => attr.as_ref() == "media",
                _ => false,
            };
            if !neutral && !metadata && !implemented {
                result
                    .unsupported
                    .push("author attribute semantics is not implemented");
                return result;
            }
        }
        if name == "meta" {
            if let Some(pragma)=element.get_attribute_string_value(&LocalName::from("http-equiv")) {
                let content=element.get_attribute_string_value(&LocalName::from("content"));
                metadata_bytes=metadata_bytes.saturating_add(pragma.len()).saturating_add(content.as_ref().map_or(0,String::len));
                if metadata_bytes>2*1024*1024 || !retained_html_utf8_content_type(&pragma,content.as_deref()) {
                    result.unsupported.push("metadata pragma semantics is not implemented"); return result;
                }
            }
        }
        if matches!(name.as_str(),"style"|"link") {
            if let Some(media)=element.get_attribute_string_value(&LocalName::from("media")) {
                metadata_bytes=metadata_bytes.saturating_add(media.len());
                let css_type=element.get_attribute_string_value(&LocalName::from("type"));
                let stylesheet=name=="style" || element.get_attribute_string_value(&LocalName::from("rel"))
                    .is_some_and(|rel|rel.split_ascii_whitespace().any(|token|token.eq_ignore_ascii_case("stylesheet")));
                if media.len()>8192 || metadata_bytes>2*1024*1024 || !stylesheet ||
                    css_type.as_ref().is_some_and(|value|!value.trim().is_empty() && !value.trim().eq_ignore_ascii_case("text/css")) {
                    result.unsupported.push("non-stylesheet media semantics is not implemented"); return result;
                }
                // Servo's stylesheet MediaList already controls the retained layout.
                // Preserve that result; never reinterpret media queries as PDF semantics.
            }
        }
        if matches!(name.as_str(),"th"|"td") {
            if presentation_context && ["headers","scope"].iter().any(|attribute|
                element.get_attribute_string_value(&LocalName::from(*attribute)).is_some()) {
                result.unsupported.push("presentation cell has explicit data-header semantics"); return result;
            }
            if element.get_attribute_string_value(&LocalName::from("width")).is_some_and(|value|!retained_cell_width(&value)) {
                result.unsupported.push("cell width presentation hint is unsupported"); return result;
            }
        }
        if let Some(language) = element.get_attribute_string_value(&LocalName::from("lang")) {
            if name != "html" || language != result.language {
                result
                    .unsupported
                    .push("per-node language is not implemented");
                break;
            }
        }
        let author_id = element.get_attribute_string_value(&LocalName::from("id"));
        if let Some(id) = &author_id {
            if id.is_empty() || id.len() > 8192 || !all_ids.insert(id.clone()) {
                result.unsupported.push("ambiguous author ID");
                break;
            }
            metadata_bytes += id.len();
            if metadata_bytes > 2 * 1024 * 1024 {
                result.unsupported.push("semantic metadata budget");
                return result;
            }
        }
        let link_target = if name == "a" {
            let Some(raw) = element.get_attribute_string_value(&LocalName::from("href")) else {
                // An anchor without href has no hyperlink semantics.
                continue;
            };
            if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
                result.unsupported.push("empty or internal link destination is not implemented");
                return result;
            }
            let Some(target) = element.downcast::<HTMLAnchorElement>()
                .and_then(|anchor| anchor.full_href_url_for_user_interface()) else {
                result.unsupported.push("link destination is not resolvable");
                return result;
            };
            let target = target.to_string();
            metadata_bytes += target.len();
            if target.len() > 8192 || metadata_bytes > 2 * 1024 * 1024 {
                result.unsupported.push("semantic link metadata budget");
                return result;
            }
            Some(target)
        } else { None };
        let presentation_table = name == "table" && element.get_attribute_string_value(&LocalName::from("role"))
            .is_some_and(|role|matches!(role.trim().to_ascii_lowercase().as_str(),"presentation"|"none"));
        if presentation_table { presentation_tables.insert(node.to_opaque().id()); }
        let role = match name.as_str() {
            "html" | "head" | "meta" | "title" | "style" | "link" | "script" | "body" | "span" => continue,
            "div" => "division",
            "table" if presentation_table => "division",
            "thead" | "tbody" | "tfoot" | "tr" | "th" | "td" if presentation_context => "division",
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
            "p" => "paragraph",
            "strong" => "strong",
            "em" => "emphasis",
            "section" => "section",
            "a" => "link",
            "img" => "figure",
            "ul" | "ol" => "list",
            "li" => "list-item",
            "table" => "table",
            "tr" => "table-row",
            "th" => "table-header",
            "td" => "table-data",
            "colgroup" | "col" => {
                use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
                let direct = node.ancestors().next();
                inspected += 1;
                let valid_parent = direct.as_ref().and_then(|node| node.downcast::<Element>())
                    .is_some_and(|parent| *parent.namespace() == ns!(html) &&
                        if name == "colgroup" { parent.local_name().as_ref() == "table" }
                        else { parent.local_name().as_ref() == "colgroup" });
                if inspected > 262144 || !valid_parent {
                    result.unsupported.push("column descriptor has invalid table placement");
                    return result;
                }
                let span = element.get_attribute_string_value(&LocalName::from("span"));
                if span.as_ref().is_some_and(|value| value.parse::<u32>().ok().is_none_or(|n| n == 0 || n > 1000)) {
                    result.unsupported.push("column descriptor span is invalid or unsupported");
                    return result;
                }
                let mut child_columns = 0usize;
                for descendant in node.traverse_preorder(ShadowIncluding::Yes).skip(1) {
                    inspected += 1;
                    if inspected > 262144 { result.unsupported.push("semantic DOM budget"); return result; }
                    if let Some(child) = descendant.downcast::<Element>() {
                        if name != "colgroup" || *child.namespace() != ns!(html) || child.local_name().as_ref() != "col" {
                            result.unsupported.push("column descriptor has authored content"); return result;
                        }
                        child_columns += 1;
                    } else if descendant.GetNodeValue().is_some_and(|value| !value.to_string().trim().is_empty()) {
                        result.unsupported.push("column descriptor has authored content"); return result;
                    }
                }
                if span.is_some() && child_columns > 0 {
                    result.unsupported.push("column group span conflicts with child columns"); return result;
                }
                // Column descriptors carry layout authority, never logical PDF content.
                // Their attributes are still checked individually by the outer traversal.
                continue;
            },
            "thead" | "tbody" | "tfoot" => {
                let Some(table) = table else {
                    result.unsupported.push("row group without table");
                    break;
                };
                let next = next_group.entry(table).or_default();
                row_groups.insert(node.to_opaque().id(), *next);
                if name == "thead" { thead_groups.insert((table, *next)); }
                *next += 1;
                continue;
            },
            _ => {
                result
                    .unsupported
                    .push("author structure is not implemented");
                break;
            },
        };
        let mut has_paint = fragment_tags.contains(&tag);
        if !has_paint {
            for descendant in node.traverse_preorder(ShadowIncluding::Yes) {
                inspected += 1;
                if inspected > 262144 {
                    result.unsupported.push("semantic DOM budget");
                    return result;
                }
                let descendant_tag = combine_id_with_fragment_type(
                    descendant.to_opaque().id(),
                    FragmentType::FragmentBody,
                );
                if fragment_tags.contains(&descendant_tag) {
                    has_paint = true;
                    break;
                }
            }
        }
        if !has_paint {
            suppressed.insert(node.to_opaque().id());
            continue;
        }
        if role == "figure" {
            match element.get_attribute_string_value(&LocalName::from("alt")) {
                None => {
                    result.unsupported.push("image alternative is absent");
                    break;
                },
                Some(alt) if alt.is_empty() => {
                    result.decorative_images.push(tag);
                    continue;
                },
                Some(alt) if alt.trim().is_empty() || alt.len() > 8192 => {
                    result.unsupported.push("image alternative is invalid");
                    break;
                },
                Some(alt) => {
                    metadata_bytes += alt.len();
                    if metadata_bytes > 2 * 1024 * 1024 {
                        result.unsupported.push("semantic metadata budget");
                        return result;
                    }

                    let id = push_author_node(&mut result.nodes, parent, role);
                    result.nodes[id as usize].alt = Some(alt);
                    result.nodes[id as usize]
                        .items
                        .push(LayoutDebugSemanticItem::Source {
                            tag_id: tag,
                            source_kind: "image",
                        });
                    owners.insert(node.to_opaque().id(), id);
                    continue;
                },
            }
        }
        if role == "list-item" {
            let direct = node.ancestors().next();
            inspected += 1;
            if inspected > 262144
                || direct
                    .as_ref()
                    .and_then(|node| node.downcast::<Element>())
                    .is_none_or(|element| !matches!(element.local_name().as_ref(), "ul" | "ol"))
            {
                result
                    .unsupported
                    .push("list item must be a direct HTML list child");
                break;
            }
        }
        let id = push_author_node(&mut result.nodes, parent, role);
        let entry = &mut result.nodes[id as usize];
        entry.author_id = author_id;
        entry.target = link_target;
        if role == "link" { link_tags.push((id, tag)); }
        if role == "heading" {
            entry.level = name.as_bytes()[1] - b'0';
        }
        if role == "list" {
            entry.numbering = Some(if name == "ul" { "unordered" } else { "decimal" }.into());
        }
        if role == "table-row" {
            let Some(group) = group else {
                result
                    .unsupported
                    .push("row has no authoritative row group");
                break;
            };
            entry.group = group;
        }
        if role == "table-header" || role == "table-data" {
            let header_names = element
                .get_attribute_string_value(&LocalName::from("headers"))
                .unwrap_or_default();
            if header_names.len() > 8192 {
                result.unsupported.push("table header reference budget");
                return result;
            }
            if element.get_attribute_string_value(&LocalName::from("headers")).is_some() {
                explicit_header_attributes.insert(id);
            }
            entry.headers = header_names
                .split_ascii_whitespace()
                .map(str::to_owned)
                .collect();
            metadata_bytes += entry.headers.iter().map(String::len).sum::<usize>();
            let mut spans = [entry.row_span, entry.col_span];
            for (index, attribute) in ["rowspan", "colspan"].into_iter().enumerate() {
                if let Some(value) = element.get_attribute_string_value(&LocalName::from(attribute))
                {
                    match value.parse::<u32>() {
                        Ok(value) if value <= 16384 && (value > 0 || attribute == "rowspan") => {
                            spans[index] = value
                        },
                        _ => {
                            result
                                .unsupported
                                .push("table span is invalid or unsupported");
                            return result;
                        },
                    }
                }
            }
            entry.row_span = spans[0];
            entry.col_span = spans[1];
            if role == "table-header" {
                match element
                    .get_attribute_string_value(&LocalName::from("scope"))
                    .as_deref()
                {
                    Some("row") => entry.scope = Some("row".into()),
                    Some("col") => entry.scope = Some("column".into()),
                    None => { auto_headers.insert(id); },
                    _ => {
                        result
                            .unsupported
                            .push("table header scope is absent or unsupported");
                        break;
                    },
                }
            }
        }
        if metadata_bytes > 2 * 1024 * 1024 {
            result.unsupported.push("semantic metadata budget");
            break;
        }
        if role == "list-item" {
            let label = push_author_node(&mut result.nodes, Some(id), "list-label");
            result.nodes[label as usize]
                .items
                .push(LayoutDebugSemanticItem::Source {
                    tag_id: tag,
                    source_kind: "marker",
                });
            let body = push_author_node(&mut result.nodes, Some(id), "list-body");
            owners.insert(node.to_opaque().id(), body);
        } else {
            owners.insert(node.to_opaque().id(), id);
        }
    }
    if result.unsupported.is_empty() {
        let tables = result
            .nodes
            .iter()
            .filter(|node| node.role == "table")
            .map(|node| node.id)
            .collect::<Vec<_>>();
        for table in tables {
            let rows = result.nodes[table as usize]
                .items
                .iter()
                .filter_map(|item| match item {
                    LayoutDebugSemanticItem::Child { id } => Some(*id),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if rows.iter().any(|row| result.nodes[*row as usize].items.iter().any(|item| matches!(item, LayoutDebugSemanticItem::Child{id} if auto_headers.contains(id)))) {
                // A deliberately narrow HTML auto-header case: one leading THEAD row
                // of unit TH cells, followed only by ordinary TD rows of equal width.
                // Explicit headers (including headers="") disable this inference.
                let first = rows.first().copied();
                let mut width = None;
                let mut inferred = Vec::new();
                for (index, row) in rows.iter().copied().enumerate() {
                    inspected += 1;
                    if inspected > 262144 { result.unsupported.push("semantic DOM budget"); return result; }
                    let entry = &result.nodes[row as usize];
                    let leading = index == 0 && thead_groups.contains(&(table, entry.group));
                    if index > 0 && first.is_some_and(|first| result.nodes[first as usize].group == entry.group) {
                        result.unsupported.push("auto table headers require a single leading header row"); return result;
                    }
                    let mut columns = 0u32;
                    for item in &entry.items {
                        inspected += 1;
                        if inspected > 262144 { result.unsupported.push("semantic DOM budget"); return result; }
                        let LayoutDebugSemanticItem::Child{id} = item else { result.unsupported.push("auto header grid has non-cell content"); return result; };
                        let cell = &result.nodes[*id as usize];
                        if cell.row_span != 1 || explicit_header_attributes.contains(id) ||
                            (leading && (cell.role != "table-header" || cell.col_span != 1 || cell.scope.as_deref().is_some_and(|scope| scope != "column"))) ||
                            (!leading && cell.role != "table-data") {
                            result.unsupported.push("auto table headers are ambiguous or explicitly overridden"); return result;
                        }
                        columns = match columns.checked_add(cell.col_span) { Some(n) if n <= 16384 => n, _ => { result.unsupported.push("table grid budget"); return result; } };
                        if auto_headers.contains(id) { inferred.push(*id); }
                    }
                    if index == 0 { if !leading || columns == 0 { result.unsupported.push("auto table headers require leading THEAD"); return result; } width = Some(columns); }
                    else if width != Some(columns) { result.unsupported.push("auto header table grid is irregular"); return result; }
                }
                for id in inferred { result.nodes[id as usize].scope = Some("column".into()); }
            }
            let mut ends = vec![rows.len(); rows.len()];
            let mut group_end = rows.len();
            for index in (0..rows.len()).rev() {
                if index + 1 < rows.len()
                    && result.nodes[rows[index] as usize].group
                        != result.nodes[rows[index + 1] as usize].group
                {
                    group_end = index + 1;
                }
                ends[index] = group_end;
            }
            for (index, &row) in rows.iter().enumerate() {
                let end = ends[index];
                let cells = result.nodes[row as usize]
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        LayoutDebugSemanticItem::Child { id } => Some(*id),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                for cell in cells {
                    if result.nodes[cell as usize].row_span == 0 {
                        result.nodes[cell as usize].row_span = (end - index) as u32;
                    }
                }
            }
        }
    }
    // Annotation objects follow the link's logical text/children, independent
    // of painting or the placement of wrapped annotation rectangles.
    for (id, tag_id) in link_tags {
        result.nodes[id as usize].items.push(LayoutDebugSemanticItem::Source {
            tag_id,
            source_kind: "link",
        });
    }
    result
}

/// A simple guard structure that restore the user interacting state when dropped
#[derive(Default)]
pub(crate) struct ScriptUserInteractingGuard {
    was_interacting: bool,
    user_interaction_cell: Rc<Cell<bool>>,
}

impl ScriptUserInteractingGuard {
    fn new(user_interaction_cell: Rc<Cell<bool>>) -> Self {
        let was_interacting = user_interaction_cell.get();
        user_interaction_cell.set(true);
        Self {
            was_interacting,
            user_interaction_cell,
        }
    }
}

impl Drop for ScriptUserInteractingGuard {
    fn drop(&mut self) {
        self.user_interaction_cell.set(self.was_interacting)
    }
}

/// This is the `ScriptThread`'s version of [`UserContents`] with the difference that user
/// stylesheets are represented as parsed `DocumentStyleSheet`s instead of simple source strings.
struct ScriptThreadUserContents {
    user_scripts: Rc<Vec<UserScript>>,
    user_stylesheets: Rc<Vec<DocumentStyleSheet>>,
}

impl ScriptThreadUserContents {
    fn new(user_contents: UserContents, shared_locks: &SharedRwLocks) -> Self {
        let user_stylesheets = user_contents
            .stylesheets
            .iter()
            .map(|user_stylesheet| {
                DocumentStyleSheet(ServoArc::new(Stylesheet::from_str(
                    user_stylesheet.source(),
                    user_stylesheet.url().into(),
                    Origin::User,
                    ServoArc::new(shared_locks.ua_or_user.wrap(MediaList::empty())),
                    shared_locks.ua_or_user.clone(),
                    None,
                    Some(&RustLogReporter),
                    QuirksMode::NoQuirks,
                    AllowImportRules::Yes,
                )))
            })
            .collect();
        Self {
            user_scripts: Rc::new(user_contents.scripts),
            user_stylesheets: Rc::new(user_stylesheets),
        }
    }
}

#[derive(Clone, MallocSizeOf)]
pub struct SharedRwLocks {
    pub author: SharedRwLock,
    pub ua_or_user: SharedRwLock,
}

impl Default for SharedRwLocks {
    fn default() -> Self {
        Self {
            author: SharedRwLock::new(),
            ua_or_user: SharedRwLock::new(),
        }
    }
}

#[derive(JSTraceable)]
// ScriptThread instances are rooted on creation, so this is okay
#[cfg_attr(crown, expect(crown::unrooted_must_root))]
pub struct ScriptThread {
    /// A reference to the currently operating `ScriptThread`. This should always be
    /// upgradable to an `Rc` as long as the `ScriptThread` is running.
    #[no_trace]
    this: Weak<ScriptThread>,

    /// Stable identity assigned by the Constellation to this ScriptThread.
    #[no_trace]
    event_loop_id: ScriptEventLoopId,

    /// Events received while controlled, released one at a time by the internal driver.
    #[no_trace]
    controlled_pending_events: RefCell<VecDeque<MixedMessage>>,

    /// Control requests received while another command is being answered.
    #[no_trace]
    controlled_pending_requests: RefCell<VecDeque<ControlledDocumentTimeRequest>>,

    /// Qualifies producer emptiness only across fresh post-task checkpoints.
    #[no_trace]
    controlled_document_producer_observer: RefCell<ControlledDocumentProducerObserver>,

    /// Checked ordinary-input revision and the latest single-use advance precondition.
    #[no_trace]
    controlled_document_time_state: RefCell<ControlledDocumentTimeState>,

    /// <https://html.spec.whatwg.org/multipage/#last-render-opportunity-time>
    #[no_trace]
    last_render_opportunity_time: Cell<Option<DocumentTime>>,

    /// The documents for pipelines managed by this thread
    documents: DomRefCell<DocumentCollection>,
    /// The window proxies known by this thread
    window_proxies: Rc<ScriptWindowProxies>,
    /// A list of data pertaining to loads that have not yet received a network response
    incomplete_loads: DomRefCell<Vec<InProgressLoad>>,
    /// A vector containing parser contexts which have not yet been fully processed
    incomplete_parser_contexts: IncompleteParserContexts,
    /// An [`ImageCacheFactory`] to use for creating [`ImageCache`]s for all of the
    /// child `Pipeline`s.
    #[no_trace]
    image_cache_factory: Arc<dyn ImageCacheFactory>,

    /// A [`ScriptThreadReceivers`] holding all of the incoming `Receiver`s for messages
    /// to this [`ScriptThread`].
    receivers: ScriptThreadReceivers,

    /// A [`ScriptThreadSenders`] that holds all outgoing sending channels necessary to communicate
    /// to other parts of Servo.
    senders: ScriptThreadSenders,

    /// A handle to the resource thread. This is an `Arc` to avoid running out of file descriptors if
    /// there are many iframes.
    #[no_trace]
    resource_threads: ResourceThreads,

    #[no_trace]
    storage_threads: StorageThreads,

    /// A queue of tasks to be executed in this script-thread.
    task_queue: TaskQueue<MainThreadScriptMsg>,

    /// The dedicated means of communication with the background-hang-monitor for this script-thread.
    #[no_trace]
    background_hang_monitor: Box<dyn BackgroundHangMonitor>,
    /// A flag set to `true` by the BHM on exit, and checked from within the interrupt handler.
    closing: Arc<AtomicBool>,

    /// A [`TimerScheduler`] used to schedule timers for this [`ScriptThread`]. Timers are handled
    /// in the [`ScriptThread`] event loop.
    #[no_trace]
    timer_scheduler: RefCell<TimerScheduler>,

    /// The document-observable clock shared by this event loop's Window realms and timer queue.
    #[no_trace]
    document_clock: DocumentClock,

    /// Optional sticky execution ledger installed with the controlled document clock.
    #[no_trace]
    document_execution_ledger: Option<DocumentExecutionLedger>,

    /// Linearizable watermarks for same-event-loop producers that can affect document visuals.
    #[no_trace]
    document_producer_fence: DocumentProducerFence,

    /// Advances only after this ScriptThread finishes a Window microtask checkpoint.
    #[no_trace]
    document_producer_checkpoint: Cell<DocumentProducerCheckpoint>,

    /// A proxy to the `SystemFontService` to use for accessing system font lists.
    #[no_trace]
    system_font_service: Arc<SystemFontServiceProxy>,

    /// The JavaScript runtime.
    js_runtime: Rc<Runtime>,

    /// List of pipelines that have been owned and closed by this script thread.
    #[no_trace]
    closed_pipelines: DomRefCell<FxHashSet<PipelineId>>,

    /// <https://html.spec.whatwg.org/multipage/#microtask-queue>
    microtask_queue: Rc<MicrotaskQueue>,

    mutation_observers: Rc<ScriptMutationObservers>,

    /// A handle to the WebGL thread
    #[no_trace]
    webgl_chan: Option<WebGLPipeline>,

    /// The WebXR device registry
    #[no_trace]
    #[cfg(feature = "webxr")]
    webxr_registry: Option<webxr_api::Registry>,

    /// The worklet thread pool
    worklet_thread_pool: DomRefCell<Option<Rc<WorkletThreadPool>>>,

    /// A list of pipelines containing documents that finished loading all their blocking
    /// resources during a turn of the event loop.
    /// TODO(43149): Remove when document replacement is implemented
    docs_with_no_blocking_loads: DomRefCell<FxHashSet<Dom<Document>>>,

    /// <https://html.spec.whatwg.org/multipage/#custom-element-reactions-stack>
    custom_element_reaction_stack: Rc<CustomElementReactionStack>,

    /// Cross-process access to `Paint`'s API.
    #[no_trace]
    paint_api: CrossProcessPaintApi,

    /// Periodically print out on which events script threads spend their processing time.
    profile_script_events: bool,

    /// Unminify Javascript.
    unminify_js: bool,

    /// Directory with stored unminified scripts
    local_script_source: Option<String>,

    /// Unminify Css.
    unminify_css: bool,

    /// The [`SharedRwLocks`] that are used by all Stylo operations in this ScriptThread.
    #[no_trace]
    shared_style_locks: SharedRwLocks,

    /// A map from [`UserContentManagerId`] to its [`UserContents`]. This is initialized
    /// with a copy of the map in constellation (via the `InitialScriptState`). After that,
    /// the constellation forwards any mutations to this `ScriptThread` using messages.
    #[no_trace]
    user_contents_for_manager_id:
        RefCell<FxHashMap<UserContentManagerId, ScriptThreadUserContents>>,

    /// Application window's GL Context for Media player
    #[no_trace]
    player_context: WindowGLContext,

    /// A map from pipelines to all owned nodes ever created in this script thread
    #[no_trace]
    pipeline_to_node_ids: DomRefCell<FxHashMap<PipelineId, NodeIdSet>>,

    /// Code is running as a consequence of a user interaction
    is_user_interacting: Rc<Cell<bool>>,

    /// Identity manager for WebGPU resources
    #[no_trace]
    #[cfg(feature = "webgpu")]
    gpu_id_hub: Arc<IdentityHub>,

    /// A factory for making new layouts. This allows layout to depend on script.
    #[no_trace]
    layout_factory: Arc<dyn LayoutFactory>,

    /// The [`TimerId`] of a ScriptThread-scheduled "update the rendering" call, if any.
    /// The ScriptThread schedules calls to "update the rendering," but the renderer can
    /// also do this when animating. Renderer-based calls always take precedence.
    #[no_trace]
    scheduled_update_the_rendering: RefCell<Option<TimerId>>,

    /// Whether an animation tick or ScriptThread-triggered rendering update is pending. This might
    /// either be because the Servo renderer is managing animations and the [`ScriptThread`] has
    /// received a [`ScriptThreadMessage::TickAllAnimations`] message, because the [`ScriptThread`]
    /// itself is managing animations the timer fired triggering a [`ScriptThread`]-based
    /// animation tick, or if there are no animations running and the [`ScriptThread`] has noticed a
    /// change that requires a rendering update.
    needs_rendering_update: Arc<AtomicBool>,

    debugger_global: Dom<DebuggerGlobalScope>,

    debugger_paused: Cell<bool>,

    /// A list of URLs that can access privileged internal APIs.
    #[no_trace]
    privileged_urls: Vec<ServoUrl>,

    devtools_state: DevtoolsState,
}

struct BHMExitSignal {
    closing: Arc<AtomicBool>,
    js_context: ThreadSafeJSContext,
}

impl BackgroundHangMonitorExitSignal for BHMExitSignal {
    fn signal_to_exit(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.js_context.request_interrupt_callback();
    }
}

#[expect(unsafe_code)]
unsafe extern "C" fn interrupt_callback(_cx: *mut UnsafeJSContext) -> bool {
    let res = ScriptThread::can_continue_running();
    if !res {
        ScriptThread::prepare_for_shutdown();
    }
    res
}

/// In the event of thread panic, all data on the stack runs its destructor. However, there
/// are no reachable, owning pointers to the DOM memory, so it never gets freed by default
/// when the script thread fails. The ScriptMemoryFailsafe uses the destructor bomb pattern
/// to forcibly tear down the JS realms for pages associated with the failing ScriptThread.
struct ScriptMemoryFailsafe<'a> {
    owner: Option<&'a ScriptThread>,
}

impl<'a> ScriptMemoryFailsafe<'a> {
    fn neuter(&mut self) {
        self.owner = None;
    }

    fn new(owner: &'a ScriptThread) -> ScriptMemoryFailsafe<'a> {
        ScriptMemoryFailsafe { owner: Some(owner) }
    }
}

impl Drop for ScriptMemoryFailsafe<'_> {
    fn drop(&mut self) {
        if let Some(owner) = self.owner {
            for (_, document) in owner.documents.borrow().iter() {
                document.window().clear_js_runtime_for_script_deallocation();
            }
        }
    }
}

impl ScriptThreadFactory for ScriptThread {
    fn create(
        state: InitialScriptState,
        layout_factory: Arc<dyn LayoutFactory>,
        image_cache_factory: Arc<dyn ImageCacheFactory>,
        background_hang_monitor_register: Box<dyn BackgroundHangMonitorRegister>,
    ) -> JoinHandle<()> {
        // Setup pipeline-namespace-installing for all threads in this process.
        // Idempotent in single-process mode.
        PipelineNamespace::set_installer_sender(state.namespace_request_sender.clone());

        let script_thread_id = state.id;
        thread::Builder::new()
            .name(format!("Script#{script_thread_id}"))
            .stack_size(8 * 1024 * 1024) // 8 MiB stack to be consistent with other browsers.
            .spawn(move || {
                profile_traits::debug_event!(
                    "ScriptThread::spawned",
                    script_thread_id = script_thread_id.to_string()
                );
                thread_state::initialize(ThreadState::SCRIPT);
                PipelineNamespace::install(state.pipeline_namespace_id);
                ScriptEventLoopId::install(state.id);
                let memory_profiler_sender = state.memory_profiler_sender.clone();
                let reporter_name = format!("script-reporter-{script_thread_id:?}");
                let (script_thread, mut cx) = ScriptThread::new(
                    state,
                    layout_factory,
                    image_cache_factory,
                    background_hang_monitor_register,
                );
                SCRIPT_THREAD_ROOT.with(|root| {
                    root.set(Some(Rc::as_ptr(&script_thread)));
                });
                let mut failsafe = ScriptMemoryFailsafe::new(&script_thread);

                memory_profiler_sender.run_with_memory_reporting(
                    || script_thread.start(&mut cx),
                    reporter_name,
                    ScriptEventLoopSender::MainThread {
                        sender: script_thread.senders.self_sender.clone(),
                        producer_fence: script_thread.document_producer_fence.clone(),
                    },
                    CommonScriptMsg::CollectReports,
                );

                // This must always be the very last operation performed before the thread completes
                failsafe.neuter();
            })
            .expect("Thread spawning failed")
    }
}

#[servo_tracing::instrument_all(skip_all)]
impl ScriptThread {
    pub(crate) fn runtime_handle() -> ParentRuntime {
        with_optional_script_thread(|script_thread| {
            script_thread.unwrap().js_runtime.prepare_for_new_child()
        })
    }

    pub(crate) fn can_continue_running() -> bool {
        with_script_thread(|script_thread| script_thread.can_continue_running_inner())
    }

    pub(crate) fn prepare_for_shutdown() {
        with_script_thread(|script_thread| {
            script_thread.prepare_for_shutdown_inner();
        })
    }

    pub(crate) fn mutation_observers() -> Rc<ScriptMutationObservers> {
        with_script_thread(|script_thread| script_thread.mutation_observers.clone())
    }

    pub(crate) fn microtask_queue() -> Rc<MicrotaskQueue> {
        with_script_thread(|script_thread| script_thread.microtask_queue.clone())
    }

    pub(crate) fn shared_style_locks(&self) -> &SharedRwLocks {
        &self.shared_style_locks
    }

    pub(crate) fn mark_document_with_no_blocked_loads(doc: &Document) {
        with_script_thread(|script_thread| {
            script_thread
                .docs_with_no_blocking_loads
                .borrow_mut()
                .insert(Dom::from_ref(doc));
        })
    }

    pub(crate) fn page_headers_available(
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        metadata: Option<&Metadata>,
        origin: MutableOrigin,
        cx: &mut js::context::JSContext,
    ) -> Option<DomRoot<ServoParser>> {
        with_script_thread(|script_thread| {
            script_thread.handle_page_headers_available(
                webview_id,
                pipeline_id,
                metadata,
                origin,
                cx,
            )
        })
    }

    /// Process a single event as if it were the next event
    /// in the queue for this window event-loop.
    /// Returns a boolean indicating whether further events should be processed.
    pub(crate) fn process_event(msg: CommonScriptMsg, cx: &mut js::context::JSContext) -> bool {
        with_script_thread(|script_thread| {
            if !script_thread.can_continue_running_inner() {
                return false;
            }
            script_thread.handle_msg_from_script(MainThreadScriptMsg::Common(msg), cx);
            true
        })
    }

    /// Schedule a [`TimerEventRequest`] on this [`ScriptThread`]'s [`TimerScheduler`].
    pub(crate) fn schedule_timer(&self, request: TimerEventRequest) -> TimerId {
        self.timer_scheduler.borrow_mut().schedule_timer(request)
    }

    /// Cancel a the [`TimerEventRequest`] for the given [`TimerId`] on this
    /// [`ScriptThread`]'s [`TimerScheduler`].
    pub(crate) fn cancel_timer(&self, timer_id: TimerId) {
        self.timer_scheduler.borrow_mut().cancel_timer(timer_id)
    }

    /// Return the document clock for the current ScriptThread.
    pub(crate) fn current_document_clock() -> DocumentClock {
        with_script_thread(|script_thread| script_thread.document_clock.clone())
    }

    /// Return the fence shared by every participating Window realm on this ScriptThread.
    pub(crate) fn document_producer_fence(&self) -> DocumentProducerFence {
        self.document_producer_fence.clone()
    }

    /// Return the latest token created after a completed Window microtask checkpoint.
    pub(crate) fn document_producer_checkpoint(&self) -> DocumentProducerCheckpoint {
        self.document_producer_checkpoint.get()
    }

    /// Mechanically observe producer watermarks at the latest completed microtask checkpoint.
    pub(crate) fn observe_document_producers(
        &self,
        observer: &mut DocumentProducerObserver,
    ) -> Result<DocumentProducerObservation, DocumentProducerFenceError> {
        observer.observe(
            &self.document_producer_fence,
            self.document_producer_checkpoint(),
        )
    }

    /// Observe the current finite timer deadline without activating it.
    pub(crate) fn finite_timer_deadline(
        &self,
    ) -> Result<Option<TimerDeadlineSnapshot>, TimerControlError> {
        self.timer_scheduler.borrow().finite_deadline_snapshot()
    }

    // https://html.spec.whatwg.org/multipage/#await-a-stable-state
    pub(crate) fn await_stable_state(cx: &JSContext, task: Microtask) {
        with_script_thread(|script_thread| {
            script_thread.microtask_queue.enqueue(cx, task);
        });
    }

    /// Check that two origins are "similar enough",
    /// for now only used to prevent cross-origin JS url evaluation.
    ///
    /// <https://github.com/whatwg/html/issues/2591>
    fn check_load_origin(source: &LoadOrigin, target: &OriginSnapshot) -> bool {
        match source {
            LoadOrigin::Constellation | LoadOrigin::WebDriver => {
                // Always allow loads initiated by the constellation or webdriver.
                true
            },
            LoadOrigin::Script(source_origin) => source_origin.same_origin_domain(target),
        }
    }

    /// Inform the `ScriptThread` that it should make a call to
    /// [`ScriptThread::update_the_rendering`] as soon as possible, as the rendering
    /// update timer has fired or the renderer has asked us for a new rendering update.
    pub(crate) fn set_needs_rendering_update(&self) {
        self.needs_rendering_update.store(true, Ordering::Relaxed);
    }

    /// <https://html.spec.whatwg.org/multipage/#navigate-to-a-javascript:-url>
    pub(crate) fn can_navigate_to_javascript_url(
        cx: &mut js::context::JSContext,
        initiator_global: &GlobalScope,
        target_global: &GlobalScope,
        load_data: &mut LoadData,
        container: Option<&Element>,
    ) -> bool {
        // Step 3. If initiatorOrigin is not same origin-domain with targetNavigable's active document's origin, then return.
        //
        // Important re security. See https://github.com/servo/servo/issues/23373
        if !Self::check_load_origin(&load_data.load_origin, &target_global.origin().snapshot()) {
            return false;
        }

        // Step 5: If the result of should navigation request of type be blocked by
        // Content Security Policy? given request and cspNavigationType is "Blocked", then return. [CSP]
        if initiator_global
            .get_csp_list()
            .should_navigation_request_be_blocked(cx, initiator_global, load_data, container)
        {
            return false;
        }

        true
    }

    /// Attempt to navigate a global to a javascript: URL. Returns true if a new document is created.
    /// <https://html.spec.whatwg.org/multipage/#navigate-to-a-javascript:-url>
    pub(crate) fn navigate_to_javascript_url(
        cx: &mut js::context::JSContext,
        initiator_global: &GlobalScope,
        target_global: &GlobalScope,
        load_data: &mut LoadData,
        container: Option<&Element>,
        initial_insertion: Option<bool>,
    ) -> bool {
        // Step 6. If the result of should navigation request of type be blocked by Content Security Policy? given request and cspNavigationType is "Blocked", then return.
        if !Self::can_navigate_to_javascript_url(
            cx,
            initiator_global,
            target_global,
            load_data,
            container,
        ) {
            return false;
        }

        // Step 7. Let newDocument be the result of evaluating a javascript: URL given targetNavigable,
        // url, initiatorOrigin, and userInvolvement.
        let Some(body) = Self::eval_js_url(cx, target_global, &load_data.url) else {
            // Step 8. If newDocument is null:
            let window_proxy = target_global.as_window().window_proxy();
            if let Some(frame_element) = window_proxy
                .frame_element()
                .and_then(Castable::downcast::<HTMLIFrameElement>)
            {
                // Step 8.1 If initialInsertion is true and targetNavigable's active document's is initial about:blank is true, then run the iframe load event steps given targetNavigable's container.
                if initial_insertion == Some(true) && frame_element.is_initial_blank_document() {
                    frame_element.run_iframe_load_event_steps(cx);
                }
            }
            // Step 8.2. Return.
            return false;
        };

        // Step 11. of <https://html.spec.whatwg.org/multipage/#evaluate-a-javascript:-url>.
        // Let response be a new response with
        // URL         targetNavigable's active document's URL
        // header list « (`Content-Type`, `text/html;charset=utf-8`) »
        // body        the UTF-8 encoding of result, as a body
        load_data.js_eval_result = Some(body);
        load_data.url = target_global.get_url();
        load_data
            .headers
            .typed_insert(headers::ContentType::from(mime::TEXT_HTML_UTF_8));
        true
    }

    pub(crate) fn get_top_level_for_browsing_context(
        sender_webview_id: WebViewId,
        sender_pipeline_id: PipelineId,
        browsing_context_id: BrowsingContextId,
    ) -> Option<WebViewId> {
        with_script_thread(|script_thread| {
            script_thread.ask_constellation_for_top_level_info(
                sender_webview_id,
                sender_pipeline_id,
                browsing_context_id,
            )
        })
    }

    pub(crate) fn find_window(id: PipelineId) -> Option<DomRoot<Window>> {
        with_script_thread(|script_thread| script_thread.documents.borrow().find_window(id))
    }

    pub(crate) fn find_document(id: PipelineId) -> Option<DomRoot<Document>> {
        with_script_thread(|script_thread| script_thread.documents.borrow().find_document(id))
    }

    /// Creates a guard that sets user_is_interacting to true and returns the
    /// state of user_is_interacting on drop of the guard.
    /// Notice that you need to use `let _guard = ...` as `let _ = ...` is not enough
    #[must_use]
    pub(crate) fn user_interacting_guard() -> ScriptUserInteractingGuard {
        with_script_thread(|script_thread| {
            ScriptUserInteractingGuard::new(script_thread.is_user_interacting.clone())
        })
    }

    pub(crate) fn is_user_interacting() -> bool {
        with_script_thread(|script_thread| script_thread.is_user_interacting.get())
    }

    pub(crate) fn get_fully_active_document_ids(&self) -> FxHashSet<PipelineId> {
        self.documents
            .borrow()
            .iter()
            .filter_map(|(id, document)| {
                if document.is_fully_active() {
                    Some(id)
                } else {
                    None
                }
            })
            .fold(FxHashSet::default(), |mut set, id| {
                let _ = set.insert(id);
                set
            })
    }

    pub(crate) fn window_proxies() -> Rc<ScriptWindowProxies> {
        with_script_thread(|script_thread| script_thread.window_proxies.clone())
    }

    pub(crate) fn find_window_proxy_by_name(name: &DOMString) -> Option<DomRoot<WindowProxy>> {
        with_script_thread(|script_thread| {
            script_thread.window_proxies.find_window_proxy_by_name(name)
        })
    }

    /// The worklet will use the given `ImageCache`.
    pub(crate) fn worklet_thread_pool(image_cache: Arc<dyn ImageCache>) -> Rc<WorkletThreadPool> {
        with_optional_script_thread(|script_thread| {
            let script_thread = script_thread.unwrap();
            script_thread
                .worklet_thread_pool
                .borrow_mut()
                .get_or_insert_with(|| {
                    let init = WorkletGlobalScopeInit {
                        to_script_thread_sender: script_thread.senders.self_sender.clone(),
                        resource_threads: script_thread.resource_threads.clone(),
                        storage_threads: script_thread.storage_threads.clone(),
                        mem_profiler_chan: script_thread.senders.memory_profiler_sender.clone(),
                        time_profiler_chan: script_thread.senders.time_profiler_sender.clone(),
                        devtools_chan: script_thread.senders.devtools_server_sender.clone(),
                        script_to_constellation_sender: script_thread
                            .senders
                            .pipeline_to_constellation_sender
                            .clone(),
                        to_embedder_sender: script_thread
                            .senders
                            .pipeline_to_embedder_sender
                            .clone(),
                        image_cache,
                        #[cfg(feature = "webgpu")]
                        gpu_id_hub: script_thread.gpu_id_hub.clone(),
                    };
                    Rc::new(WorkletThreadPool::spawn(init))
                })
                .clone()
        })
    }

    fn handle_register_paint_worklet(
        &self,
        pipeline_id: PipelineId,
        name: Atom,
        properties: Vec<Atom>,
        painter: Box<dyn Painter>,
    ) {
        let Some(window) = self.documents.borrow().find_window(pipeline_id) else {
            warn!("Paint worklet registered after pipeline {pipeline_id} closed.");
            return;
        };

        window
            .layout_mut()
            .register_paint_worklet_modules(name, properties, painter);
    }

    pub(crate) fn custom_element_reaction_stack() -> Rc<CustomElementReactionStack> {
        with_optional_script_thread(|script_thread| {
            script_thread
                .as_ref()
                .unwrap()
                .custom_element_reaction_stack
                .clone()
        })
    }

    pub(crate) fn enqueue_callback_reaction(
        cx: &mut js::context::JSContext,
        element: &Element,
        reaction: CallbackReaction,
        definition: Option<Rc<CustomElementDefinition>>,
    ) {
        with_script_thread(|script_thread| {
            script_thread
                .custom_element_reaction_stack
                .enqueue_callback_reaction(cx, element, reaction, definition);
        })
    }

    pub(crate) fn enqueue_upgrade_reaction(
        cx: &js::context::JSContext,
        element: &Element,
        definition: Rc<CustomElementDefinition>,
    ) {
        with_script_thread(|script_thread| {
            script_thread
                .custom_element_reaction_stack
                .enqueue_upgrade_reaction(cx, element, definition);
        })
    }

    pub(crate) fn invoke_backup_element_queue(cx: &mut js::context::JSContext) {
        with_script_thread(|script_thread| {
            script_thread
                .custom_element_reaction_stack
                .invoke_backup_element_queue(cx);
        })
    }

    pub(crate) fn save_node_id(pipeline: PipelineId, node_id: String) {
        with_script_thread(|script_thread| {
            script_thread
                .pipeline_to_node_ids
                .borrow_mut()
                .entry(pipeline)
                .or_default()
                .insert(node_id);
        })
    }

    pub(crate) fn has_node_id(pipeline: PipelineId, node_id: &str) -> bool {
        with_script_thread(|script_thread| {
            script_thread
                .pipeline_to_node_ids
                .borrow()
                .get(&pipeline)
                .is_some_and(|node_ids| node_ids.contains(node_id))
        })
    }

    /// Creates a new script thread.
    #[servo_tracing::instrument(name = "ScripThread::new", level = "debug", skip_all)]
    pub(crate) fn new(
        state: InitialScriptState,
        layout_factory: Arc<dyn LayoutFactory>,
        image_cache_factory: Arc<dyn ImageCacheFactory>,
        background_hang_monitor_register: Box<dyn BackgroundHangMonitorRegister>,
    ) -> (Rc<ScriptThread>, js::context::JSContext) {
        let (self_sender, self_receiver) = unbounded();
        let document_clock = DocumentClock::new(state.document_clock);
        let document_execution_ledger = document_clock.execution_ledger();
        let producer_state_change_notifier = controlled_producer_state_change_notifier(
            &document_clock,
            &state.script_to_embedder_sender,
        );
        let document_producer_fence = DocumentProducerFence::with_execution_ledger_and_notifier(
            document_execution_ledger.clone(),
            producer_state_change_notifier,
        );
        let mut runtime = Runtime::new(Some(ScriptEventLoopSender::MainThread {
            sender: self_sender.clone(),
            producer_fence: document_producer_fence.clone(),
        }));
        runtime
            .microtask_queue
            .install_execution_ledger(document_execution_ledger.clone());

        // SAFETY: We ensure that only one JSContext exists in this thread.
        // This is the first one and the only one
        let mut cx = unsafe { runtime.cx() };

        unsafe {
            SetWindowProxyClass(&cx, GetWindowProxyClass());
            JS_AddInterruptCallback(&cx, Some(interrupt_callback));
        }

        let constellation_receiver = state
            .constellation_to_script_receiver
            .route_preserving_errors();

        // Ask the router to proxy IPC messages from the devtools to us.
        let devtools_server_sender = state.devtools_server_sender;
        let (ipc_devtools_sender, ipc_devtools_receiver) = generic_channel::channel().unwrap();
        let devtools_server_receiver = ipc_devtools_receiver.route_preserving_errors();

        let task_queue = TaskQueue::new(self_receiver, self_sender.clone());

        let closing = Arc::new(AtomicBool::new(false));
        let background_hang_monitor_exit_signal = BHMExitSignal {
            closing: closing.clone(),
            js_context: runtime.thread_safe_js_context(),
        };

        let background_hang_monitor = background_hang_monitor_register.register_component(
            // TODO: We shouldn't rely on this PipelineId as a ScriptThread can have multiple
            // Pipelines and any of them might disappear at any time.
            MonitoredComponentId(state.id, MonitoredComponentType::Script),
            Duration::from_millis(1000),
            Duration::from_millis(5000),
            Box::new(background_hang_monitor_exit_signal),
        );

        let (image_cache_sender, image_cache_receiver) = unbounded();

        let receivers = ScriptThreadReceivers {
            constellation_receiver,
            image_cache_receiver,
            devtools_server_receiver,
            // Initialized to `never` until WebGPU is initialized.
            #[cfg(feature = "webgpu")]
            webgpu_receiver: RefCell::new(crossbeam_channel::never()),
        };

        let opts = opts::get();
        let senders = ScriptThreadSenders {
            self_sender,
            #[cfg(feature = "bluetooth")]
            bluetooth_sender: state.bluetooth_sender,
            constellation_sender: state.constellation_to_script_sender,
            pipeline_to_constellation_sender: state.script_to_constellation_sender,
            pipeline_to_embedder_sender: state.script_to_embedder_sender.clone(),
            image_cache_sender,
            time_profiler_sender: state.time_profiler_sender,
            memory_profiler_sender: state.memory_profiler_sender,
            devtools_server_sender,
            devtools_client_to_script_thread_sender: ipc_devtools_sender,
        };

        let microtask_queue = runtime.microtask_queue.clone();
        #[cfg(feature = "webgpu")]
        let gpu_id_hub = Arc::new(IdentityHub::default());

        let debugger_global = DebuggerGlobalScope::new(
            PipelineId::new(),
            senders.devtools_server_sender.clone(),
            senders.devtools_client_to_script_thread_sender.clone(),
            senders.memory_profiler_sender.clone(),
            senders.time_profiler_sender.clone(),
            senders.pipeline_to_constellation_sender.clone(),
            senders.pipeline_to_embedder_sender.clone(),
            state.resource_threads.clone(),
            state.storage_threads.clone(),
            #[cfg(feature = "webgpu")]
            gpu_id_hub.clone(),
            &mut cx,
        );

        debugger_global.execute(&mut cx);

        let shared_style_locks = Default::default();
        let user_contents_for_manager_id =
            FxHashMap::from_iter(state.user_contents_for_manager_id.into_iter().map(
                |(user_content_manager_id, user_contents)| {
                    (
                        user_content_manager_id,
                        ScriptThreadUserContents::new(user_contents, &shared_style_locks),
                    )
                },
            ));

        (
            Rc::new_cyclic(|weak_script_thread| {
                runtime.set_script_thread(weak_script_thread.clone());
                Self {
                    documents: DomRefCell::new(DocumentCollection::default()),
                    last_render_opportunity_time: Default::default(),
                    window_proxies: Default::default(),
                    incomplete_loads: DomRefCell::new(vec![]),
                    incomplete_parser_contexts: IncompleteParserContexts(RefCell::new(vec![])),
                    senders,
                    receivers,
                    image_cache_factory,
                    resource_threads: state.resource_threads,
                    storage_threads: state.storage_threads,
                    task_queue,
                    background_hang_monitor,
                    closing,
                    timer_scheduler: RefCell::new(TimerScheduler::with_clock(
                        document_clock.clone(),
                    )),
                    document_clock,
                    document_execution_ledger,
                    document_producer_fence,
                    document_producer_checkpoint: Cell::new(DocumentProducerCheckpoint::ZERO),
                    event_loop_id: state.id,
                    controlled_pending_events: Default::default(),
                    controlled_pending_requests: Default::default(),
                    controlled_document_producer_observer: Default::default(),
                    controlled_document_time_state: Default::default(),
                    microtask_queue,
                    js_runtime: Rc::new(runtime),
                    closed_pipelines: DomRefCell::new(FxHashSet::default()),
                    mutation_observers: Default::default(),
                    system_font_service: Arc::new(state.system_font_service.to_proxy()),
                    webgl_chan: state.webgl_chan,
                    #[cfg(feature = "webxr")]
                    webxr_registry: state.webxr_registry,
                    worklet_thread_pool: Default::default(),
                    docs_with_no_blocking_loads: Default::default(),
                    custom_element_reaction_stack: Rc::new(CustomElementReactionStack::new()),
                    paint_api: state.cross_process_paint_api,
                    profile_script_events: opts
                        .debug
                        .is_enabled(DiagnosticsLoggingOption::ProfileScriptEvents),
                    unminify_js: opts.unminify_js,
                    local_script_source: opts.local_script_source.clone(),
                    unminify_css: opts.unminify_css,
                    shared_style_locks,
                    user_contents_for_manager_id: RefCell::new(user_contents_for_manager_id),
                    player_context: state.player_context,
                    pipeline_to_node_ids: Default::default(),
                    is_user_interacting: Rc::new(Cell::new(false)),
                    #[cfg(feature = "webgpu")]
                    gpu_id_hub,
                    layout_factory,
                    scheduled_update_the_rendering: Default::default(),
                    needs_rendering_update: Arc::new(AtomicBool::new(false)),
                    debugger_global: debugger_global.as_traced(),
                    debugger_paused: Cell::new(false),
                    privileged_urls: state.privileged_urls,
                    this: weak_script_thread.clone(),
                    devtools_state: Default::default(),
                }
            }),
            cx,
        )
    }

    /// Check if we are closing.
    fn can_continue_running_inner(&self) -> bool {
        if self.closing.load(Ordering::SeqCst) {
            return false;
        }
        true
    }

    /// We are closing, ensure no script can run and potentially hang.
    fn prepare_for_shutdown_inner(&self) {
        let docs = self.documents.borrow();
        for (_, document) in docs.iter() {
            document
                .owner_global()
                .task_manager()
                .cancel_all_tasks_and_ignore_future_tasks();
        }
    }

    /// Starts the script thread. After calling this method, the script thread will loop receiving
    /// messages on its port.
    pub(crate) fn start(&self, cx: &mut js::context::JSContext) {
        debug!("Starting script thread.");
        while if self.document_clock.is_controlled() {
            self.handle_controlled_document_time(cx)
        } else {
            self.handle_msgs(cx)
        } {
            // Go on...
            debug!("Running script thread.");
        }
        debug!("Stopped script thread.");
    }

    /// Process input events as part of a "update the rendering task".
    fn process_pending_input_events(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
    ) {
        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            warn!("Processing pending input events for closed pipeline {pipeline_id}.");
            return;
        };
        // Do not handle events if the BC has been, or is being, discarded
        if document.window().Closed() {
            warn!("Input event sent to a pipeline with a closed window {pipeline_id}.");
            return;
        }
        if !document.event_handler().has_pending_input_events() {
            return;
        }

        let _guard = ScriptUserInteractingGuard::new(self.is_user_interacting.clone());
        document.event_handler().handle_pending_input_events(cx);
    }

    fn cancel_scheduled_update_the_rendering(&self) {
        if let Some(timer_id) = self.scheduled_update_the_rendering.borrow_mut().take() {
            self.timer_scheduler.borrow_mut().cancel_timer(timer_id);
        }
    }

    fn schedule_update_the_rendering_timer_if_necessary(&self, delay: Duration) {
        if self.scheduled_update_the_rendering.borrow().is_some() {
            return;
        }

        debug!("Scheduling ScriptThread animation frame.");
        let trigger_script_thread_animation = self.needs_rendering_update.clone();
        let timer_id = self.schedule_timer(TimerEventRequest {
            callback: Box::new(move || {
                trigger_script_thread_animation.store(true, Ordering::Relaxed);
            }),
            duration: delay,
        });

        *self.scheduled_update_the_rendering.borrow_mut() = Some(timer_id);
    }

    /// <https://html.spec.whatwg.org/multipage/#update-the-rendering>
    ///
    /// Attempt to update the rendering and then do a microtask checkpoint if rendering was
    /// actually updated.
    ///
    /// Returns true if any reflows produced a new display list.
    pub(crate) fn update_the_rendering(&self, cx: &mut js::context::JSContext) -> bool {
        if !self.begin_controlled_rendering_opportunity() {
            return false;
        }
        let frame_time = self
            .document_clock
            .rendering_time()
            .expect("update the rendering requires a supported document clock");
        self.last_render_opportunity_time
            .set(Some(frame_time.document_time()));
        self.cancel_scheduled_update_the_rendering();
        self.needs_rendering_update.store(false, Ordering::Relaxed);

        if !self.can_continue_running_inner() {
            return false;
        }

        // TODO(#31242): the filtering of docs is extended to not exclude the ones that
        // has pending initial observation targets
        // https://w3c.github.io/IntersectionObserver/#pending-initial-observation

        // > 2. Let docs be all fully active Document objects whose relevant agent's event loop
        // > is eventLoop, sorted arbitrarily except that the following conditions must be
        // > met:
        //
        // > Any Document B whose container document is A must be listed after A in the
        // > list.
        //
        // > If there are two documents A and B that both have the same non-null container
        // > document C, then the order of A and B in the list must match the
        // > shadow-including tree order of their respective navigable containers in C's
        // > node tree.
        //
        // > In the steps below that iterate over docs, each Document must be processed in
        // > the order it is found in the list.
        let documents_in_order = self.documents.borrow().documents_in_order();

        // TODO: The specification reads: "for doc in docs" at each step whereas this runs all
        // steps per doc in docs. Currently `<iframe>` resizing depends on a parent being able to
        // queue resize events on a child and have those run in the same call to this method, so
        // that needs to be sorted out to fix this.
        let mut painters_generating_frames = FxHashSet::default();
        for pipeline_id in documents_in_order.iter() {
            let document = self
                .documents
                .borrow()
                .find_document(*pipeline_id)
                .expect("Got pipeline for Document not managed by this ScriptThread.");

            if !document.is_fully_active() {
                continue;
            }

            if document.waiting_on_canvas_image_updates() {
                continue;
            }

            // Step 3. Filter non-renderable documents:
            // Remove from docs any Document object doc for which any of the following are true:
            if
            // doc is render-blocked;
            document.is_render_blocked()
            // doc's visibility state is "hidden";
            // TODO: Currently, this would mean that the script thread does nothing, since
            // documents aren't currently correctly set to the visible state when navigating

            // doc's rendering is suppressed for view transitions; or
            // TODO

            // doc's node navigable doesn't currently have a rendering opportunity.
            //
            // This is implicitly the case when we call this method
            {
                continue;
            }

            // Clear this as early as possible so that any callbacks that
            // trigger new reasons for updating the rendering don't get lost.
            document.clear_rendering_update_reasons();

            // TODO(#31581): The steps in the "Revealing the document" section need to be implemented
            // `process_pending_input_events` handles the focusing steps as well as other events
            // from `Paint`.

            // TODO: Should this be broken and to match the specification more closely? For instance see
            // https://html.spec.whatwg.org/multipage/#flush-autofocus-candidates.
            self.process_pending_input_events(cx, *pipeline_id);

            // > 8. For each doc of docs, run the resize steps for doc. [CSSOMVIEW]
            let resized = document.window().run_the_resize_steps(cx);

            // > 9. For each doc of docs, run the scroll steps for doc.
            document.run_the_scroll_steps(cx);

            // > 10. For each doc of docs, evaluate media queries and report changes for doc.
            //
            // Resize is the most common cause, but media queries can also change because
            // of the platform theme (`prefers-color-scheme`) or other media features.
            // The window tracks those via `pending_media_query_evaluation`, so we only
            // pay the cost when something has actually changed.
            let media_features_changed = document.window().take_pending_media_query_evaluation();
            if resized || media_features_changed {
                document
                    .window()
                    .evaluate_media_queries_and_report_changes(cx);
            }
            if resized {
                // https://html.spec.whatwg.org/multipage/#img-environment-changes
                // As per the spec, this can be run at any time.
                document.react_to_environment_changes(cx);
            }

            let mut realm = enter_auto_realm(cx, &*document);
            let cx = &mut realm.current_realm();

            // > 11. For each doc of docs, update animations and send events for doc, passing
            // > in relative high resolution time given frameTimestamp and doc's relevant
            // > global object as the timestamp [WEBANIMATIONS]
            document.update_animations_and_send_events(cx, frame_time);

            // TODO(#31866): Implement "run the fullscreen steps" from
            // https://fullscreen.spec.whatwg.org/multipage/#run-the-fullscreen-steps.

            // TODO(#31868): Implement the "context lost steps" from
            // https://html.spec.whatwg.org/multipage/#context-lost-steps.

            // > 14. For each doc of docs, run the animation frame callbacks for doc, passing
            // > in the relative high resolution time given frameTimestamp and doc's
            // > relevant global object as the timestamp.
            document.run_the_animation_frame_callbacks(cx, frame_time);

            // Run the resize observer steps.
            let mut depth = Default::default();
            while document.gather_active_resize_observations_at_depth(&depth) {
                // Note: this will reflow the doc.
                depth = document.broadcast_active_resize_observations(cx);
            }

            if document.has_skipped_resize_observations() {
                document.deliver_resize_loop_error_notification(cx);
                // Ensure that another turn of the event loop occurs to process
                // the skipped observations.
                document.add_rendering_update_reason(
                    RenderingUpdateReason::ResizeObserverStartedObservingTarget,
                );
            }

            // <https://html.spec.whatwg.org/multipage/#focus-fixup-rule>
            // > For each doc of docs, if the focused area of doc is not a focusable area, then run the
            // > focusing steps for doc's viewport, and set doc's relevant global object's navigation API's
            // > focus changed during ongoing navigation to false.
            document.focus_handler().perform_focus_fixup_rule(cx);

            // TODO: Perform pending transition operations from
            // https://drafts.csswg.org/css-view-transitions/#perform-pending-transition-operations.

            // > 19. For each doc of docs, run the update intersection observations steps for doc,
            // > passing in the relative high resolution time given now and
            // > doc's relevant global object as the timestamp. [INTERSECTIONOBSERVER]
            // TODO(stevennovaryo): The time attribute should be relative to the time origin of the global object
            document.update_intersection_observer_steps(cx, CrossProcessInstant::now());

            // TODO: Mark paint timing from https://w3c.github.io/paint-timing.

            // > Step 22: For each doc of docs, update the rendering or user interface of
            // > doc and its node navigable to reflect the current state.
            if self.document_clock.is_controlled() {
                // Controlled capture binds Script's rendering epoch to a real Layout/Paint
                // display list. Rendering reasons such as a no-op ResizeObserver can otherwise
                // advance Script alone and leave an exact capture permanently unreservable.
                document.window().layout().set_needs_new_display_list();
            }
            if document.update_the_rendering(cx).0.needs_frame() {
                painters_generating_frames.insert(document.webview_id().into());
            }

            // TODO: Process top layer removals according to
            // https://drafts.csswg.org/css-position-4/#process-top-layer-removals.
        }

        let should_generate_frame = !painters_generating_frames.is_empty();
        if should_generate_frame {
            self.paint_api
                .generate_frame(painters_generating_frames.into_iter().collect());
        }

        // Perform a microtask checkpoint as the specifications says that *update the rendering*
        // should be run in a task and a microtask checkpoint is always done when running tasks.
        self.perform_a_microtask_checkpoint(cx);
        should_generate_frame
    }

    /// Schedule a rendering update ("update the rendering"), if necessary. This
    /// can be necessary for a couple reasons. For instance, when the DOM
    /// changes a scheduled rendering update becomes necessary if one isn't
    /// scheduled already. Another example is if rAFs are running but no display
    /// lists are being produced. In that case the [`ScriptThread`] is
    /// responsible for scheduling animation ticks.
    fn maybe_schedule_rendering_opportunity_after_ipc_message(
        &self,
        built_any_display_lists: bool,
    ) {
        let needs_rendering_update = self
            .documents
            .borrow()
            .iter()
            .any(|(_, document)| document.needs_rendering_update());
        let running_animations = self.documents.borrow().iter().any(|(_, document)| {
            document.is_fully_active() &&
                !document.window().throttled() &&
                (document.animations().running_animation_count() != 0 ||
                    document.has_active_request_animation_frame_callbacks())
        });

        // If we are not running animations and no rendering update is
        // necessary, just exit early and schedule the next rendering update
        // when it becomes necessary.
        if !needs_rendering_update && !running_animations {
            return;
        }

        // If animations are running and a reflow in this event loop iteration
        // produced a display list, rely on the renderer to inform us of the
        // next animation tick / rendering opportunity.
        if renderer_may_drive_rendering(&self.document_clock) &&
            running_animations &&
            built_any_display_lists
        {
            return;
        }

        // There are two possibilities: rendering needs to be updated or we are
        // scheduling a new animation tick because animations are running, but
        // not changing the DOM. In the later case we can wait a bit longer
        // until the next "update the rendering" call as it's more efficient to
        // slow down rAFs that don't change the DOM.
        //
        // TODO: Should either of these delays be reduced to also reduce update latency?
        let animation_delay = if running_animations && !needs_rendering_update {
            // 30 milliseconds (33 FPS) is used here as the rendering isn't changing
            // so it isn't a problem to slow down rAF callback calls. In addition, this allows
            // renderer-based ticks to arrive first.
            Duration::from_millis(30)
        } else {
            // 20 milliseconds (50 FPS) is used here in order to allow any renderer-based
            // animation ticks to arrive first.
            Duration::from_millis(20)
        };

        let now = self
            .document_clock
            .now_for_surface(DocumentTimeSurface::UpdateRendering)
            .expect("rendering opportunity scheduling requires a supported document clock");
        let remaining_delay = remaining_rendering_opportunity_delay(
            self.last_render_opportunity_time.get(),
            now,
            animation_delay,
        )
        .expect("the document clock cannot move backwards between rendering opportunities");
        self.schedule_update_the_rendering_timer_if_necessary(remaining_delay);
    }

    /// Fulfill the possibly-pending pending `document.fonts.ready` promise if
    /// all web fonts have loaded.
    fn maybe_fulfill_font_ready_promises(&self, cx: &mut js::context::JSContext) {
        let mut sent_message = false;
        for (_, document) in self.documents.borrow().iter() {
            sent_message = document.maybe_fulfill_font_ready_promise(cx) || sent_message;
        }

        if sent_message {
            self.perform_a_microtask_checkpoint(cx);
        }
    }

    /// If any `Pipeline`s are waiting to become ready for the purpose of taking a
    /// screenshot, check to see if the `Pipeline` is now ready and send a message to the
    /// Constellation, if so.
    fn maybe_resolve_pending_screenshot_readiness_requests(&self, cx: &mut js::context::JSContext) {
        for (_, document) in self.documents.borrow().iter() {
            document
                .window()
                .maybe_resolve_pending_screenshot_readiness_requests(cx);
        }
    }

    fn document_execution_is_terminal(&self) -> bool {
        self.document_execution_ledger
            .as_ref()
            .is_some_and(|ledger| ledger.observation().terminal.is_some())
    }

    fn begin_controlled_ordinary_task(&self) -> bool {
        self.document_execution_ledger
            .as_ref()
            .is_none_or(|ledger| ledger.begin_ordinary_task().is_ok())
    }

    fn begin_controlled_rendering_opportunity(&self) -> bool {
        self.document_execution_ledger
            .as_ref()
            .is_none_or(|ledger| ledger.begin_rendering_opportunity().is_ok())
    }

    /// Account one non-rejecting invocation of the central DOM mutation-record hook.
    pub(crate) fn record_document_mutation_record() {
        with_optional_script_thread(|script_thread| {
            if let Some(ledger) = script_thread
                .and_then(|script_thread| script_thread.document_execution_ledger.as_ref())
            {
                ledger.record_mutation_record();
            }
        });
    }

    fn queue_controlled_input(&self, event: MixedMessage) {
        let ordinary_event = enqueue_controlled_input(
            &mut self.controlled_pending_events.borrow_mut(),
            &mut self.controlled_pending_requests.borrow_mut(),
            event,
        );
        {
            let mut state = self.controlled_document_time_state.borrow_mut();
            state.record_ordinary_inputs(u64::from(ordinary_event));
            if ordinary_event {
                state.invalidate_capture_authority();
            }
        }
        // The producer which owns this task may have signalled before the host's latest
        // observation. Wake again after the controlled pending queue changes so the host cannot
        // sleep while the task needed to release that producer remains gated here.
        wake_controlled_owner_after_ordinary_input(
            &self.senders.pipeline_to_embedder_sender,
            u64::from(ordinary_event),
        );
    }

    fn queue_controlled_page_event(&self, event: MixedMessage) {
        self.controlled_pending_events.borrow_mut().push_back(event);
        {
            let mut state = self.controlled_document_time_state.borrow_mut();
            state.record_ordinary_inputs(1);
            state.invalidate_capture_authority();
        }
        // Keep the wake strictly after both RefCell mutations. A host woken before the queue
        // commit could observe Empty and go back to sleep with no later signal.
        wake_controlled_owner_after_ordinary_input(&self.senders.pipeline_to_embedder_sender, 1);
    }

    fn drain_ready_controlled_inputs(&self) -> bool {
        let fully_active = self.get_fully_active_document_ids();
        let mut input = std::iter::from_fn(|| {
            self.receivers
                .try_recv_controlled(&self.task_queue, &fully_active)
        });
        let batch = drain_controlled_input_batch(
            &mut self.controlled_pending_events.borrow_mut(),
            &mut self.controlled_pending_requests.borrow_mut(),
            &mut input,
        );
        let mut state = self.controlled_document_time_state.borrow_mut();
        state.record_ordinary_inputs(batch.ordinary_events);
        if batch.ordinary_events != 0 {
            state.invalidate_capture_authority();
        }
        drop(state);
        wake_controlled_owner_after_ordinary_input(
            &self.senders.pipeline_to_embedder_sender,
            batch.ordinary_events,
        );
        batch.saturated
    }

    fn invalidate_controlled_capture_authority(&self) {
        self.controlled_document_time_state
            .borrow_mut()
            .invalidate_capture_authority();
    }

    fn send_controlled_document_time_response(
        &self,
        request: &ControlledDocumentTimeRequest,
        result: Result<DocumentTimeControlObservation, DocumentTimeControlError>,
    ) -> bool {
        let Some(source_pipeline_id) = request.target.pipelines.first().copied() else {
            warn!("Cannot route controlled document-time response for an empty pipeline target");
            return true;
        };
        self.senders
            .pipeline_to_constellation_sender
            .send((
                request.target.webview_id,
                source_pipeline_id,
                ScriptToConstellationMessage::ControlledDocumentTimeResponse(
                    request.request_id,
                    Box::new(result),
                ),
            ))
            .is_ok()
    }

    fn validate_controlled_document_time_authority(
        &self,
        target: &DocumentTimeControlTarget,
    ) -> Result<(), DocumentTimeControlError> {
        if target.event_loop_id != self.event_loop_id {
            self.controlled_document_producer_observer
                .borrow_mut()
                .invalidate();
            self.invalidate_controlled_capture_authority();
            return Err(DocumentTimeControlError::TargetChanged {
                expected: Box::new(target.clone()),
                observed: None,
            });
        }
        if let Some(error) = self.document_clock.terminal_error() {
            self.controlled_document_producer_observer
                .borrow_mut()
                .invalidate();
            return Err(DocumentTimeControlError::Clock(error));
        }
        if let Some(surface) = self.document_clock.unsupported_surface() {
            self.controlled_document_producer_observer
                .borrow_mut()
                .invalidate();
            self.invalidate_controlled_capture_authority();
            return Err(DocumentTimeControlError::UnsupportedSurface(surface));
        }
        if target.pipelines.iter().any(|pipeline_id| {
            self.documents
                .borrow()
                .find_document(*pipeline_id)
                .is_some_and(|document| document.webview_id() != target.webview_id)
        }) {
            self.controlled_document_producer_observer
                .borrow_mut()
                .invalidate();
            self.invalidate_controlled_capture_authority();
            return Err(DocumentTimeControlError::TargetChanged {
                expected: Box::new(target.clone()),
                observed: None,
            });
        }
        Ok(())
    }

    fn validate_controlled_document_time_target(
        &self,
        target: &DocumentTimeControlTarget,
    ) -> Result<(), DocumentTimeControlError> {
        self.validate_controlled_document_time_authority(target)?;
        let mut fully_active_pipelines: Vec<_> =
            self.get_fully_active_document_ids().into_iter().collect();
        fully_active_pipelines.sort_unstable();
        if fully_active_pipelines != target.fully_active_pipelines {
            // A transient navigation/activity target must invalidate an earlier FirstEmpty even
            // when a later turn returns to a byte-identical target snapshot.
            self.controlled_document_producer_observer
                .borrow_mut()
                .invalidate();
            self.invalidate_controlled_capture_authority();
            return Err(DocumentTimeControlError::TargetChanged {
                expected: Box::new(target.clone()),
                observed: None,
            });
        }
        Ok(())
    }

    fn controlled_document_time_observation(
        &self,
        cx: &mut js::context::JSContext,
        target: &DocumentTimeControlTarget,
        action: DocumentTimeControlAction,
        input_batch_saturated: bool,
        capture_surface: Option<DocumentCaptureSurfaceFingerprint>,
        retained_advance_token: Option<DocumentTimeAdvanceToken>,
    ) -> Result<DocumentTimeControlObservation, DocumentTimeControlError> {
        self.validate_controlled_document_time_target(target)?;

        let execution = self
            .document_execution_ledger
            .as_ref()
            .map(DocumentExecutionLedger::observation);
        let checkpoint = self.document_producer_checkpoint();
        let (snapshot, stability) = if checkpoint == DocumentProducerCheckpoint::ZERO {
            (
                self.document_producer_fence.snapshot(),
                DocumentProducerStability::NotCheckpointed,
            )
        } else {
            let observation = {
                let mut observer = self.controlled_document_producer_observer.borrow_mut();
                observer.observe_with(target, checkpoint, execution, |observer| {
                    self.observe_document_producers(observer)
                })
            };
            match observation {
                Ok(DocumentProducerObservation::Busy(snapshot)) => {
                    (snapshot, DocumentProducerStability::Busy)
                },
                Ok(DocumentProducerObservation::FirstEmpty(snapshot)) => {
                    (snapshot, DocumentProducerStability::FirstEmpty)
                },
                Ok(DocumentProducerObservation::StableEmpty(snapshot)) => {
                    (snapshot, DocumentProducerStability::StableEmpty)
                },
                Err(DocumentProducerFenceError::StaleCheckpoint { previous, observed })
                    if previous == observed =>
                {
                    (
                        self.document_producer_fence.snapshot(),
                        DocumentProducerStability::UnchangedCheckpoint,
                    )
                },
                Err(error) => return Err(DocumentTimeControlError::ProducerFence(error)),
            }
        };

        let pending_events = u64::try_from(self.controlled_pending_events.borrow().len())
            .map_err(|_| DocumentTimeControlError::QueueLengthOverflow)?;
        let documents = self.controlled_document_observations(cx, target)?;

        if let Some(surface) = self.document_clock.unsupported_surface() {
            return Err(DocumentTimeControlError::UnsupportedSurface(surface));
        }

        let now = controlled_document_time_now(&self.document_clock)?;
        let next_deadline = self
            .finite_timer_deadline()
            .map_err(DocumentTimeControlError::Timer)?;
        let producers = DocumentTimeProducerObservation {
            fence_id: self.document_producer_fence.id(),
            checkpoint,
            snapshot,
            stability,
        };
        let execution_terminal =
            execution.is_some_and(|observation| observation.terminal.is_some());
        let mut settlement_sources = self.controlled_document_settlement_sources(target, now)?;
        settlement_sources.sort_unstable();
        let input_revision = self
            .controlled_document_time_state
            .borrow()
            .input_revision()?;
        let capture_revision = ControlledCaptureRevision {
            target: target.clone(),
            clock_id: self.document_clock.id(),
            now,
            input_revision,
            pending_events,
            input_batch_saturated,
            producer_fence_id: producers.fence_id,
            producer_snapshot: producers.snapshot,
            documents: documents.clone(),
            execution,
            next_deadline,
            sources: settlement_sources,
        };
        let mechanically_qualified = capture_revision_is_mechanically_qualified(&capture_revision);
        let (source_snapshot, quiet_checkpoints_qualified) = self
            .controlled_document_time_state
            .borrow_mut()
            .capture_quiet_state
            .observe(checkpoint, capture_revision, mechanically_qualified)?;
        // `PrepareCapture` does not run a checkpoint, so the producer observer reports
        // `UnchangedCheckpoint` when preparation follows the second quiet DriveOneTurn. Preserve
        // (but never strengthen) that already-qualified StableEmpty fact only when the separate
        // normalized quiet fence still matches the exact current observation.
        let capture_producers = capture_producers_internal(producers, quiet_checkpoints_qualified);
        let advance_token = {
            let mut state = self.controlled_document_time_state.borrow_mut();
            let retained = capture_surface.and_then(|_| {
                state.restore_advance_token_for_preparation(
                    retained_advance_token,
                    target,
                    &self.document_clock,
                    now,
                    next_deadline,
                    input_revision,
                    pending_events,
                    input_batch_saturated,
                    producers,
                )
            });
            if retained.is_some() {
                retained
            } else if controlled_advance_is_qualified(
                execution_terminal,
                pending_events,
                input_batch_saturated,
                producers,
            ) {
                state.clear_advance_token();
                next_deadline
                    .map(|deadline| {
                        state.issue_advance_token(
                            target,
                            &self.document_clock,
                            now,
                            deadline,
                            pending_events,
                            input_batch_saturated,
                            producers,
                        )
                    })
                    .transpose()?
            } else {
                state.clear_advance_token();
                // Still force sticky input-revision overflow into the typed control result.
                state.input_revision()?;
                None
            }
        };
        let capture_preparation = capture_surface
            .map(|surface| {
                let blockers = capture_blockers_internal(
                    target,
                    &surface,
                    pending_events,
                    input_batch_saturated,
                    capture_producers,
                    &documents,
                    execution,
                    next_deadline.is_some(),
                    &source_snapshot,
                    quiet_checkpoints_qualified,
                );
                let precondition = if blockers.is_empty() {
                    let document_epochs = documents
                        .iter()
                        .map(|document| DocumentCaptureDocumentEpoch {
                            pipeline_id: document.pipeline_id,
                            script_rendering_epoch: document
                                .script_rendering_epoch
                                .expect("qualified capture document must have an epoch"),
                            readiness_blockers: document.readiness_blockers.clone(),
                        })
                        .collect();
                    Some(Box::new(
                        self.controlled_document_time_state
                            .borrow_mut()
                            .issue_capture_precondition(
                                target,
                                &self.document_clock,
                                now,
                                input_revision,
                                pending_events,
                                input_batch_saturated,
                                capture_producers,
                                execution
                                    .expect("qualified capture must have an execution observation"),
                                next_deadline,
                                source_snapshot.clone(),
                                document_epochs,
                                surface,
                            )?,
                    ))
                } else {
                    None
                };
                Ok(DocumentCapturePreparation {
                    surface,
                    sources: source_snapshot.clone(),
                    blockers,
                    precondition,
                })
            })
            .transpose()?;

        Ok(DocumentTimeControlObservation {
            target: target.clone(),
            now,
            next_deadline,
            advance_token,
            pending_events,
            input_batch_saturated,
            action,
            producers,
            documents,
            execution,
            capture_preparation,
            capture_commit: None,
        })
    }

    fn controlled_document_settlement_sources(
        &self,
        target: &DocumentTimeControlTarget,
        now: DocumentTime,
    ) -> Result<Vec<DocumentSettlementSource>, DocumentTimeControlError> {
        let mut sources = Vec::new();
        for pipeline_id in &target.fully_active_pipelines {
            let Some(document) = self.documents.borrow().find_document(*pipeline_id) else {
                continue;
            };
            if document.webview_id() != target.webview_id {
                return Err(DocumentTimeControlError::TargetChanged {
                    expected: Box::new(target.clone()),
                    observed: None,
                });
            }
            sources.extend(Self::map_controlled_settlement_sources(
                document.controlled_settlement_sources(now),
            )?);
            sources.push(DocumentSettlementSource::tracked_presence_internal(
                *pipeline_id,
                DocumentTrackedSourceKind::Worklet,
                u64::from(self.worklet_thread_pool.borrow().is_some()),
            ));
        }
        Ok(sources)
    }

    fn map_controlled_settlement_sources(
        sources: Result<Vec<DocumentSettlementSource>, DocumentClockError>,
    ) -> Result<Vec<DocumentSettlementSource>, DocumentTimeControlError> {
        sources.map_err(DocumentTimeControlError::Clock)
    }

    fn controlled_document_observations(
        &self,
        cx: &mut js::context::JSContext,
        target: &DocumentTimeControlTarget,
    ) -> Result<Vec<DocumentTimeDocumentObservation>, DocumentTimeControlError> {
        let mut documents = Vec::with_capacity(target.fully_active_pipelines.len());
        for pipeline_id in &target.fully_active_pipelines {
            let Some(document) = self.documents.borrow().find_document(*pipeline_id) else {
                documents.push(DocumentTimeDocumentObservation {
                    pipeline_id: *pipeline_id,
                    script_rendering_epoch: None,
                    readiness_blockers: vec![DocumentTimeReadinessBlocker::DocumentUnavailable],
                });
                continue;
            };
            if document.webview_id() != target.webview_id {
                return Err(DocumentTimeControlError::TargetChanged {
                    expected: Box::new(target.clone()),
                    observed: None,
                });
            }
            let script_rendering_epoch = document.current_rendering_epoch();
            let window = document.window();
            let mut realm = enter_auto_realm(cx, window.upcast::<GlobalScope>());
            let readiness_blockers =
                window.controlled_document_time_readiness(&mut realm.current_realm());
            documents.push(DocumentTimeDocumentObservation {
                pipeline_id: *pipeline_id,
                script_rendering_epoch: Some(script_rendering_epoch),
                readiness_blockers,
            });
        }

        Ok(documents)
    }

    /// Reobserve every ScriptThread-owned candidate dimension without advancing any control fence.
    fn capture_consume_observation(
        &self,
        cx: &mut js::context::JSContext,
        target: &DocumentTimeControlTarget,
        candidate: &DocumentCapturePrecondition,
        input_batch_saturated: bool,
    ) -> Result<DocumentCapturePrecondition, DocumentTimeControlError> {
        self.validate_controlled_document_time_target(target)?;
        let execution = self
            .document_execution_ledger
            .as_ref()
            .map(DocumentExecutionLedger::observation);
        let checkpoint = self.document_producer_checkpoint();
        let producer_snapshot = self.document_producer_fence.snapshot();
        let pending_events = u64::try_from(self.controlled_pending_events.borrow().len())
            .map_err(|_| DocumentTimeControlError::QueueLengthOverflow)?;
        let documents = self.controlled_document_observations(cx, target)?;
        if let Some(surface) = self.document_clock.unsupported_surface() {
            return Err(DocumentTimeControlError::UnsupportedSurface(surface));
        }
        let now = controlled_document_time_now(&self.document_clock)?;
        let next_deadline = self
            .finite_timer_deadline()
            .map_err(DocumentTimeControlError::Timer)?;
        let mut settlement_sources = self.controlled_document_settlement_sources(target, now)?;
        settlement_sources.sort_unstable();
        let input_revision = self
            .controlled_document_time_state
            .borrow()
            .input_revision()?;
        let revision = ControlledCaptureRevision {
            target: target.clone(),
            clock_id: self.document_clock.id(),
            now,
            input_revision,
            pending_events,
            input_batch_saturated,
            producer_fence_id: self.document_producer_fence.id(),
            producer_snapshot,
            documents: documents.clone(),
            execution,
            next_deadline,
            sources: settlement_sources.clone(),
        };
        let (source_epoch, quiet_checkpoints_qualified) = {
            let state = self.controlled_document_time_state.borrow();
            (
                state.capture_quiet_state.retained_source_epoch()?,
                state
                    .capture_quiet_state
                    .exact_revision_remains_qualified(&revision),
            )
        };
        let producers = DocumentTimeProducerObservation {
            fence_id: self.document_producer_fence.id(),
            checkpoint,
            snapshot: producer_snapshot,
            stability: if quiet_checkpoints_qualified {
                DocumentProducerStability::StableEmpty
            } else {
                DocumentProducerStability::UnchangedCheckpoint
            },
        };
        let document_epochs = documents
            .into_iter()
            .map(|document| {
                Ok(DocumentCaptureDocumentEpoch {
                    pipeline_id: document.pipeline_id,
                    script_rendering_epoch: document
                        .script_rendering_epoch
                        .ok_or(DocumentTimeControlError::CaptureStateChanged)?,
                    readiness_blockers: document.readiness_blockers,
                })
            })
            .collect::<Result<Vec<_>, DocumentTimeControlError>>()?;
        let execution = execution.ok_or(DocumentTimeControlError::CaptureStateChanged)?;
        Ok(DocumentCapturePrecondition::new_internal(
            candidate.id(),
            target.clone(),
            self.document_clock.id(),
            now,
            input_revision,
            pending_events,
            input_batch_saturated,
            producers,
            execution,
            next_deadline,
            DocumentSettlementSourceSnapshot::new_internal(source_epoch, settlement_sources),
            document_epochs,
            candidate.surface(),
        ))
    }

    /// Complete one of the two consume passes at a small producer/input/target linearization check.
    ///
    /// The bounded channel drain happens before acquiring the producer-fence mutex. Layout, DOM
    /// readiness, source collection, and channel callbacks therefore never run under that mutex.
    fn validate_capture_consume_pass(
        &self,
        cx: &mut js::context::JSContext,
        target: &DocumentTimeControlTarget,
        candidate: &DocumentCapturePrecondition,
        prior_input_batch_saturated: bool,
        consume_candidate: bool,
    ) -> Result<(), DocumentTimeControlError> {
        let observed =
            self.capture_consume_observation(cx, target, candidate, prior_input_batch_saturated)?;
        if observed != *candidate {
            return Err(DocumentTimeControlError::CaptureStateChanged);
        }

        // This is the pass's final bounded ready-input drain. It may invoke the wake callback, so
        // it must precede the producer-fence lock below.
        let input_batch_saturated =
            prior_input_batch_saturated | self.drain_ready_controlled_inputs();
        let expected_producers = observed.producers();
        let producer_fence = self.document_producer_fence.clone();
        let guarded = producer_fence.with_matching_snapshot(
            expected_producers.snapshot,
            || -> Result<(), DocumentTimeControlError> {
                self.validate_controlled_document_time_target(target)?;
                let pending_events = u64::try_from(self.controlled_pending_events.borrow().len())
                    .map_err(|_| DocumentTimeControlError::QueueLengthOverflow)?;
                let mut state = self.controlled_document_time_state.borrow_mut();
                let input_revision = state.input_revision()?;
                if producer_fence.id() != expected_producers.fence_id ||
                    self.document_producer_checkpoint() != expected_producers.checkpoint ||
                    input_revision != observed.input_revision() ||
                    pending_events != observed.pending_events() ||
                    input_batch_saturated != observed.input_batch_saturated()
                {
                    return Err(DocumentTimeControlError::CaptureStateChanged);
                }
                if consume_candidate {
                    state.consume_capture_precondition(candidate)
                } else {
                    state.validate_capture_precondition(candidate)
                }
            },
        );
        match guarded {
            Ok(result) => result,
            Err(_) => Err(DocumentTimeControlError::CaptureStateChanged),
        }
    }

    fn execute_capture_consume(
        &self,
        cx: &mut js::context::JSContext,
        target: &DocumentTimeControlTarget,
        request: &DocumentCaptureConsumeRequest,
        prior_input_batch_saturated: bool,
    ) -> Result<DocumentTimeControlObservation, DocumentTimeControlError> {
        let result = (|| {
            self.controlled_document_time_state
                .borrow_mut()
                .validate_capture_precondition(request.precondition())?;
            let (pipeline_id, script_rendering_epoch) =
                validate_capture_consume_request(request, target)?;

            // Pass one proves the complete candidate immediately before reading Layout's cache.
            self.validate_capture_consume_pass(
                cx,
                target,
                request.precondition(),
                prior_input_batch_saturated,
                false,
            )?;
            let (serialized_layout_snapshot, layout_paint_epoch) = self
                .build_cached_layout_debug_snapshot(pipeline_id)
                .ok_or(DocumentTimeControlError::CaptureLayoutUnavailable)?;
            let layout_paint_epoch =
                validate_capture_layout_epoch(script_rendering_epoch, layout_paint_epoch)?;

            // Pass two repeats every fact after snapshot construction and takes the candidate only
            // inside the final producer-fence match. That take is the consume linearization point.
            self.validate_capture_consume_pass(cx, target, request.precondition(), false, true)?;

            let candidate = request.precondition();
            let ticket = request.ticket();
            let documents = candidate
                .documents()
                .iter()
                .map(|document| DocumentTimeDocumentObservation {
                    pipeline_id: document.pipeline_id,
                    script_rendering_epoch: Some(document.script_rendering_epoch),
                    readiness_blockers: document.readiness_blockers.clone(),
                })
                .collect();
            let commit = DocumentCaptureCommit::new_internal(
                candidate.id(),
                ticket.id(),
                target.clone(),
                pipeline_id,
                script_rendering_epoch,
                candidate.surface(),
                ticket.presentation_generation(),
                ticket.publish_generation(),
                layout_paint_epoch,
                serialized_layout_snapshot,
            );
            Ok(DocumentTimeControlObservation {
                target: target.clone(),
                now: candidate.now(),
                next_deadline: candidate.next_deadline(),
                advance_token: None,
                pending_events: candidate.pending_events(),
                input_batch_saturated: candidate.input_batch_saturated(),
                action: DocumentTimeControlAction::CaptureConsumed,
                producers: candidate.producers(),
                documents,
                execution: Some(candidate.execution()),
                capture_preparation: None,
                capture_commit: Some(Box::new(commit)),
            })
        })();
        if result.is_err() {
            // Every failed match is terminal for this retained candidate. In particular, a caller
            // cannot repair a stale ticket or state mismatch and replay the same evidence.
            self.controlled_document_time_state
                .borrow_mut()
                .invalidate_capture_precondition();
        }
        result
    }

    /// Conditionally advance one exact timer and return a committed observation.
    ///
    /// Every typed failure from this method precedes clock mutation. Once the producer-fence
    /// linearization point advances the clock, the remaining activation and observation steps are
    /// ScriptThread-local invariants and cannot be converted into a rejection.
    fn execute_conditional_advance(
        &self,
        cx: &mut js::context::JSContext,
        target: &DocumentTimeControlTarget,
        token: &DocumentTimeAdvanceToken,
        prior_input_batch_saturated: bool,
    ) -> Result<DocumentTimeControlObservation, DocumentTimeControlError> {
        if let Some(terminal) = self
            .document_execution_ledger
            .as_ref()
            .and_then(|ledger| ledger.observation().terminal)
        {
            return Err(DocumentTimeControlError::ExecutionTerminated(terminal));
        }

        // Exercise every fallible document/readiness path before the conditional mutation. Timer
        // activation does not run page script; the exact post-activation values are recaptured.
        let _ = self.controlled_document_observations(cx, target)?;
        if let Some(surface) = self.document_clock.unsupported_surface() {
            return Err(DocumentTimeControlError::UnsupportedSurface(surface));
        }

        let expected_producers = token.producers();
        let producer_fence = self.document_producer_fence.clone();
        let guarded = producer_fence.with_matching_snapshot(
            expected_producers.snapshot,
            || -> Result<(), DocumentTimeControlError> {
                // This final bounded poll occurs inside the producer snapshot lock. A producer
                // cannot acquire or complete a lease between the empty-channel check and clock
                // mutation; input that linearizes later belongs to the following turn.
                let input_batch_saturated =
                    prior_input_batch_saturated | self.drain_ready_controlled_inputs();
                self.validate_controlled_document_time_target(target)?;
                let input_revision = self
                    .controlled_document_time_state
                    .borrow()
                    .input_revision()?;
                let pending_events = u64::try_from(self.controlled_pending_events.borrow().len())
                    .map_err(|_| DocumentTimeControlError::QueueLengthOverflow)?;
                let checkpoint = self.document_producer_checkpoint();
                validate_conditional_advance_state(
                    token,
                    target,
                    &self.document_clock,
                    input_revision,
                    pending_events,
                    input_batch_saturated,
                    &producer_fence,
                    checkpoint,
                    expected_producers.snapshot,
                )?;
                // Reject a stale/cancelled/replaced deadline before a requested time can latch an
                // execution terminal. The guarded validation below repeats this exact check at
                // the clock-mutation linearization point.
                self.timer_scheduler
                    .borrow()
                    .validate_deadline_snapshot(token.deadline())
                    .map_err(DocumentTimeControlError::Timer)?;
                // Hold the execution-ledger lock across the exact scheduler validation and clock
                // mutation. A future asynchronous terminal hook must linearize on one side of this
                // guard rather than racing a stale token past a separate observation.
                let _execution_guard = controlled_advance_execution_guard(
                    self.document_execution_ledger.as_ref(),
                    token.deadline().deadline,
                )?;
                self.timer_scheduler
                    .borrow()
                    .validate_and_advance_from(token.now(), token.deadline())
                    .map_err(DocumentTimeControlError::Timer)
            },
        );
        match guarded {
            Ok(result) => result?,
            Err(mismatch) => {
                return Err(DocumentTimeControlError::AdvanceProducerChanged {
                    expected: Box::new(expected_producers),
                    observed: Box::new(DocumentTimeProducerObservation {
                        fence_id: producer_fence.id(),
                        checkpoint: self.document_producer_checkpoint(),
                        snapshot: mismatch.observed(),
                        stability: DocumentProducerStability::UnchangedCheckpoint,
                    }),
                });
            },
        }

        // Deadline identity was validated immediately before the controlled clock mutation, and
        // no other scheduler authority exists on this ScriptThread. Dispatch happens only after
        // releasing the producer lock because timer callbacks may acquire producer leases.
        self.timer_scheduler
            .borrow_mut()
            .activate_due_timer(token.deadline())
            .expect("validated controlled timer changed without ScriptThread event processing");
        self.queue_controlled_page_event(MixedMessage::TimerFired);

        let documents = self
            .controlled_document_observations(cx, target)
            .expect("controlled target changed without processing an event-loop event");
        debug_assert!(self.document_clock.unsupported_surface().is_none());
        let checkpoint = self.document_producer_checkpoint();
        debug_assert_eq!(checkpoint, expected_producers.checkpoint);
        let producers = DocumentTimeProducerObservation {
            fence_id: producer_fence.id(),
            checkpoint,
            snapshot: producer_fence.snapshot(),
            stability: DocumentProducerStability::UnchangedCheckpoint,
        };
        let pending_events = u64::try_from(self.controlled_pending_events.borrow().len())
            .expect("controlled event queue length must fit the protocol u64");

        Ok(DocumentTimeControlObservation {
            target: target.clone(),
            now: self
                .document_clock
                .try_now()
                .expect("a validated controlled clock cannot fail after monotonic advance"),
            next_deadline: self
                .finite_timer_deadline()
                .expect("a validated controlled scheduler cannot become realtime"),
            advance_token: None,
            pending_events,
            input_batch_saturated: false,
            action: DocumentTimeControlAction::TimerActivated(token.deadline()),
            producers,
            documents,
            execution: self
                .document_execution_ledger
                .as_ref()
                .map(DocumentExecutionLedger::observation),
            capture_preparation: None,
            capture_commit: None,
        })
    }

    fn process_one_controlled_event(
        &self,
        cx: &mut js::context::JSContext,
        event: MixedMessage,
    ) -> bool {
        self.timer_scheduler
            .borrow_mut()
            .dispatch_completed_timers();
        match event {
            MixedMessage::FromConstellation(ScriptThreadMessage::SpawnPipeline(
                new_pipeline_info,
            )) => {
                self.spawn_pipeline(cx, new_pipeline_info);
                self.finish_event_loop_turn(cx);
                true
            },
            MixedMessage::FromScript(MainThreadScriptMsg::Inactive) => {
                self.finish_event_loop_turn(cx);
                true
            },
            MixedMessage::FromConstellation(ScriptThreadMessage::ExitFullScreen(id)) => {
                self.profile_event(ScriptThreadEventCategory::ExitFullscreen, Some(id), || {
                    self.handle_exit_fullscreen(id, cx);
                });
                self.finish_event_loop_turn(cx);
                true
            },
            MixedMessage::FromConstellation(ScriptThreadMessage::ControlDocumentTime(..)) => {
                unreachable!("controlled requests are never queued as ordinary events")
            },
            event => self.process_sequential_events(cx, vec![event]),
        }
    }

    fn execute_controlled_document_time_request(
        &self,
        cx: &mut js::context::JSContext,
        request: ControlledDocumentTimeRequest,
        prior_input_batch_saturated: bool,
    ) -> bool {
        // ConsumeCapture retains its exact candidate through two-pass validation; every other
        // control command supersedes it. Quiet-checkpoint history remains independent so two
        // successive no-op drives can qualify the same normalized revision.
        let retained_advance_token = {
            let mut state = self.controlled_document_time_state.borrow_mut();
            begin_controlled_document_time_command(&mut state, &request.command);
            matches!(
                &request.command,
                DocumentTimeControlCommand::PrepareCapture(_)
            )
            .then(|| state.issued_advance_token.take())
            .flatten()
        };
        match &request.command {
            DocumentTimeControlCommand::AdvanceTo(token) => {
                if let Err(error) = self
                    .controlled_document_time_state
                    .borrow_mut()
                    .consume_advance_token(token)
                {
                    return self.send_controlled_document_time_response(&request, Err(error));
                }
            },
            DocumentTimeControlCommand::Observe |
            DocumentTimeControlCommand::DriveOneTurn |
            DocumentTimeControlCommand::PrepareCapture(_) |
            DocumentTimeControlCommand::ConsumeCapture(_) => {},
        }

        self.task_queue.start_event_loop_iteration();
        let mut input_batch_saturated =
            prior_input_batch_saturated | self.drain_ready_controlled_inputs();
        let prevalidation = if command_requires_exact_target_before_action(&request.command) {
            self.validate_controlled_document_time_target(&request.target)
        } else {
            self.validate_controlled_document_time_authority(&request.target)
        };
        if let Err(error) = prevalidation {
            if matches!(
                &request.command,
                DocumentTimeControlCommand::ConsumeCapture(_)
            ) {
                // ConsumeCapture bypassed the blanket invalidation above. A route/target mismatch
                // is nevertheless terminal for its single-use retained candidate.
                self.controlled_document_time_state
                    .borrow_mut()
                    .invalidate_capture_precondition();
            }
            return self.send_controlled_document_time_response(&request, Err(error));
        }
        if let DocumentTimeControlCommand::AdvanceTo(token) = &request.command {
            let result =
                self.execute_conditional_advance(cx, &request.target, token, input_batch_saturated);
            return self.send_controlled_document_time_response(&request, result);
        }
        if let DocumentTimeControlCommand::ConsumeCapture(consume) = &request.command {
            let result =
                self.execute_capture_consume(cx, &request.target, consume, input_batch_saturated);
            return self.send_controlled_document_time_response(&request, result);
        }

        let before_checkpoint = self.document_producer_checkpoint();
        let action = match &request.command {
            DocumentTimeControlCommand::Observe => Ok(DocumentTimeControlAction::Observed),
            DocumentTimeControlCommand::PrepareCapture(_) => {
                Ok(DocumentTimeControlAction::CapturePrepared)
            },
            DocumentTimeControlCommand::AdvanceTo(_) => {
                unreachable!("guarded advance returned through its committed response path")
            },
            DocumentTimeControlCommand::ConsumeCapture(_) => {
                unreachable!("capture consume returned through its committed response path")
            },
            DocumentTimeControlCommand::DriveOneTurn => {
                if self.document_execution_is_terminal() {
                    Ok(DocumentTimeControlAction::ExecutionTerminated)
                } else {
                    let next_is_ordinary_task = self
                        .controlled_pending_events
                        .borrow()
                        .front()
                        .is_some_and(controlled_event_consumes_ordinary_task_budget);
                    if next_is_ordinary_task && !self.begin_controlled_ordinary_task() {
                        // Admission happens before the event is removed or any timer/task work
                        // runs. The sticky terminal observation is definitive, not a rejection or
                        // an indeterminate transport outcome.
                        Ok(DocumentTimeControlAction::ExecutionTerminated)
                    } else {
                        let (event, is_checkpoint_turn) =
                            take_controlled_turn(&mut self.controlled_pending_events.borrow_mut());
                        if !self.process_one_controlled_event(cx, event) {
                            let _ = self.send_controlled_document_time_response(
                                &request,
                                Err(DocumentTimeControlError::ChannelClosed),
                            );
                            return false;
                        }
                        let microtask_checkpoint_advanced =
                            self.document_producer_checkpoint() > before_checkpoint;
                        if is_checkpoint_turn {
                            Ok(DocumentTimeControlAction::CheckpointTurnProcessed {
                                microtask_checkpoint_advanced,
                            })
                        } else {
                            Ok(DocumentTimeControlAction::TurnProcessed {
                                microtask_checkpoint_advanced,
                            })
                        }
                    }
                }
            },
        };

        input_batch_saturated |= self.drain_ready_controlled_inputs();
        let capture_surface = match &request.command {
            DocumentTimeControlCommand::PrepareCapture(surface) => Some(*surface),
            _ => None,
        };
        let result = action.and_then(|action| {
            self.controlled_document_time_observation(
                cx,
                &request.target,
                action,
                input_batch_saturated,
                capture_surface,
                retained_advance_token,
            )
        });
        self.send_controlled_document_time_response(&request, result)
    }

    fn handle_controlled_document_time(&self, cx: &mut js::context::JSContext) -> bool {
        let pending_request = self.controlled_pending_requests.borrow_mut().pop_front();
        if let Some(request) = pending_request {
            return self.execute_controlled_document_time_request(cx, request, false);
        }

        let lifecycle_event =
            take_controlled_lifecycle_event(&mut self.controlled_pending_events.borrow_mut());
        if let Some(event) = lifecycle_event {
            return self.process_one_controlled_event(cx, event);
        }

        self.background_hang_monitor.notify_wait();
        loop {
            let input_batch_saturated = self.drain_ready_controlled_inputs();
            let pending_request = self.controlled_pending_requests.borrow_mut().pop_front();
            if let Some(request) = pending_request {
                return self.execute_controlled_document_time_request(
                    cx,
                    request,
                    input_batch_saturated,
                );
            }

            // A bounded drain can receive shutdown while no further control command will ever
            // arrive. Process lifecycle messages before blocking for another input so Servo's
            // destructor can complete the pipeline -> event-loop -> ScriptThread shutdown chain.
            let lifecycle_event =
                take_controlled_lifecycle_event(&mut self.controlled_pending_events.borrow_mut());
            if let Some(event) = lifecycle_event {
                return self.process_one_controlled_event(cx, event);
            }

            let fully_active = self.get_fully_active_document_ids();
            let event = self.receivers.recv_controlled(
                &self.task_queue,
                &self.timer_scheduler.borrow(),
                &fully_active,
            );
            if is_controlled_lifecycle_event(&event) {
                return self.process_one_controlled_event(cx, event);
            }
            self.queue_controlled_input(event);
            let pending_request = self.controlled_pending_requests.borrow_mut().pop_front();
            if let Some(request) = pending_request {
                return self.execute_controlled_document_time_request(cx, request, false);
            }
        }
    }

    /// Handle incoming messages from other tasks and the task queue.
    fn handle_msgs(&self, cx: &mut js::context::JSContext) -> bool {
        // Proritize rendering tasks and others, and gather all other events as `sequential`.
        let mut sequential = vec![];

        // Notify the background-hang-monitor we are waiting for an event.
        self.background_hang_monitor.notify_wait();

        // Receive at least one message so we don't spinloop.
        debug!("Waiting for event.");
        let fully_active = self.get_fully_active_document_ids();
        let mut event = self.receivers.recv(
            &self.task_queue,
            &self.timer_scheduler.borrow(),
            &fully_active,
        );

        loop {
            debug!("Handling event: {event:?}");

            // Dispatch any completed timers, so that their tasks can be run below.
            self.timer_scheduler
                .borrow_mut()
                .dispatch_completed_timers();

            // https://html.spec.whatwg.org/multipage/#event-loop-processing-model step 7
            match event {
                // This has to be handled before the ResizeMsg below,
                // otherwise the page may not have been added to the
                // child list yet, causing the find() to fail.
                MixedMessage::FromConstellation(ScriptThreadMessage::SpawnPipeline(
                    new_pipeline_info,
                )) => {
                    self.spawn_pipeline(cx, new_pipeline_info);
                },
                MixedMessage::FromScript(MainThreadScriptMsg::Inactive) => {
                    // An event came-in from a document that is not fully-active, it has been stored by the task-queue.
                    // Continue without adding it to "sequential".
                },
                MixedMessage::FromConstellation(ScriptThreadMessage::ExitFullScreen(id)) => self
                    .profile_event(ScriptThreadEventCategory::ExitFullscreen, Some(id), || {
                        self.handle_exit_fullscreen(id, cx);
                    }),
                _ => {
                    sequential.push(event);
                },
            }

            // If any of our input sources has an event pending, we'll perform another
            // iteration and check for events. If there are no events pending, we'll move
            // on and execute the sequential events.
            match self.receivers.try_recv(&self.task_queue, &fully_active) {
                Some(new_event) => event = new_event,
                None => break,
            }
        }

        self.process_sequential_events(cx, sequential)
    }

    fn process_sequential_events(
        &self,
        cx: &mut js::context::JSContext,
        sequential: Vec<MixedMessage>,
    ) -> bool {
        debug!("Processing events.");
        for msg in sequential {
            debug!("Processing event {:?}.", msg);
            let category = self.categorize_msg(&msg);
            let pipeline_id = msg.pipeline_id();
            // Define a macro to be able to handle the `cx` whether the global exists or not.
            // That's because we need to enter the realm and take the `cx` from it. We cannot
            // use a `match`-statement, since the `realm` would be dropped and the `cx` would
            // outlive the branch.
            macro_rules! handle_message(
                ( $cx:ident ) => (
                    if self.closing.load(Ordering::SeqCst) {
                        // If we've received the closed signal from the BHM, only handle exit messages.
                        match msg {
                            MixedMessage::FromConstellation(ScriptThreadMessage::ExitScriptThread) => {
                                self.handle_exit_script_thread_msg($cx);
                                return false;
                            },
                            MixedMessage::FromConstellation(ScriptThreadMessage::ExitPipeline(
                                webview_id,
                                pipeline_id,
                                discard_browsing_context,
                            )) => {
                                self.handle_exit_pipeline_msg(
                                    webview_id,
                                    pipeline_id,
                                    discard_browsing_context,
                                    $cx,
                                );
                            },
                            _ => {},
                        }
                        continue;
                    }

                    let exiting = self.profile_event(category, pipeline_id, || {
                        match msg {
                            MixedMessage::FromConstellation(ScriptThreadMessage::ExitScriptThread) => {
                                self.handle_exit_script_thread_msg($cx);
                                return true;
                            },
                            MixedMessage::FromConstellation(inner_msg) => {
                                self.handle_msg_from_constellation(inner_msg, $cx)
                            },
                            MixedMessage::FromScript(inner_msg) => {
                                self.handle_msg_from_script(inner_msg, $cx)
                            },
                            MixedMessage::FromDevtools(inner_msg) => {
                                self.handle_msg_from_devtools(inner_msg, $cx)
                            },
                            MixedMessage::FromImageCache(inner_msg) => {
                                self.handle_msg_from_image_cache(inner_msg, $cx)
                            },
                            #[cfg(feature = "webgpu")]
                            MixedMessage::FromWebGPUServer(inner_msg) => {
                                self.handle_msg_from_webgpu_server(inner_msg, $cx)
                            },
                            MixedMessage::TimerFired => {},
                        }

                        false
                    });

                    // If an `ExitScriptThread` message was handled above, bail out now.
                    if exiting {
                        return false;
                    }

                    // https://html.spec.whatwg.org/multipage/#event-loop-processing-model step 6
                    // TODO(#32003): A microtask checkpoint is only supposed to be performed after running a task.
                    self.perform_a_microtask_checkpoint($cx);
                )
            );

            let global = pipeline_id.and_then(|id| self.documents.borrow().find_global(id));
            match global {
                None => {
                    handle_message!(cx);
                },
                Some(global) => {
                    let mut realm = enter_auto_realm(cx, &*global);
                    let cx = &mut realm.current_realm();
                    handle_message!(cx);
                },
            };
        }

        self.finish_event_loop_turn(cx);
        true
    }

    fn finish_event_loop_turn(&self, cx: &mut js::context::JSContext) {
        if self.document_execution_is_terminal() {
            return;
        }

        for (_, doc) in self.documents.borrow().iter() {
            let window = doc.window();
            window
                .upcast::<GlobalScope>()
                .perform_a_dom_garbage_collection_checkpoint();
        }

        // TODO(43149): Remove when document replacement is implemented
        {
            // https://html.spec.whatwg.org/multipage/#the-end step 6
            {
                let docs = self.docs_with_no_blocking_loads.borrow();
                for document in docs.iter() {
                    let mut realm = enter_auto_realm(cx, &**document);
                    let cx = &mut realm.current_realm();
                    document.maybe_queue_document_completion(cx);
                }
            }
            self.docs_with_no_blocking_loads.borrow_mut().clear();
        }

        let built_any_display_lists =
            self.needs_rendering_update.load(Ordering::Relaxed) && self.update_the_rendering(cx);

        if self.document_execution_is_terminal() {
            return;
        }

        self.maybe_fulfill_font_ready_promises(cx);
        self.maybe_resolve_pending_screenshot_readiness_requests(cx);

        // This must happen last to detect if any change above makes a rendering update necessary.
        self.maybe_schedule_rendering_opportunity_after_ipc_message(built_any_display_lists);
    }

    fn categorize_msg(&self, msg: &MixedMessage) -> ScriptThreadEventCategory {
        match *msg {
            MixedMessage::FromConstellation(ref inner_msg) => match *inner_msg {
                ScriptThreadMessage::SendInputEvent(..) => ScriptThreadEventCategory::InputEvent,
                _ => ScriptThreadEventCategory::ConstellationMsg,
            },
            MixedMessage::FromDevtools(_) => ScriptThreadEventCategory::DevtoolsMsg,
            MixedMessage::FromImageCache(_) => ScriptThreadEventCategory::ImageCacheMsg,
            MixedMessage::FromScript(ref inner_msg) => match *inner_msg {
                MainThreadScriptMsg::Common(CommonScriptMsg::Task(category, ..)) => category,
                MainThreadScriptMsg::RegisterPaintWorklet { .. } => {
                    ScriptThreadEventCategory::WorkletEvent
                },
                _ => ScriptThreadEventCategory::ScriptEvent,
            },
            #[cfg(feature = "webgpu")]
            MixedMessage::FromWebGPUServer(_) => ScriptThreadEventCategory::WebGPUMsg,
            MixedMessage::TimerFired => ScriptThreadEventCategory::TimerEvent,
        }
    }

    fn profile_event<F, R>(
        &self,
        category: ScriptThreadEventCategory,
        pipeline_id: Option<PipelineId>,
        f: F,
    ) -> R
    where
        F: FnOnce() -> R,
    {
        self.background_hang_monitor
            .notify_activity(HangAnnotation::Script(category.into()));
        let start = Instant::now();
        let value = if self.profile_script_events {
            let profiler_chan = self.senders.time_profiler_sender.clone();
            match category {
                ScriptThreadEventCategory::SpawnPipeline => {
                    time_profile!(
                        ProfilerCategory::ScriptSpawnPipeline,
                        None,
                        profiler_chan,
                        f
                    )
                },
                ScriptThreadEventCategory::ConstellationMsg => time_profile!(
                    ProfilerCategory::ScriptConstellationMsg,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::DatabaseAccessEvent => time_profile!(
                    ProfilerCategory::ScriptDatabaseAccessEvent,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::DevtoolsMsg => {
                    time_profile!(ProfilerCategory::ScriptDevtoolsMsg, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::DocumentEvent => time_profile!(
                    ProfilerCategory::ScriptDocumentEvent,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::InputEvent => {
                    time_profile!(ProfilerCategory::ScriptInputEvent, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::FileRead => {
                    time_profile!(ProfilerCategory::ScriptFileRead, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::FontLoading => {
                    time_profile!(ProfilerCategory::ScriptFontLoading, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::FormPlannedNavigation => time_profile!(
                    ProfilerCategory::ScriptPlannedNavigation,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::GeolocationEvent => {
                    time_profile!(
                        ProfilerCategory::ScriptGeolocationEvent,
                        None,
                        profiler_chan,
                        f
                    )
                },
                ScriptThreadEventCategory::NavigationAndTraversalEvent => {
                    time_profile!(
                        ProfilerCategory::ScriptNavigationAndTraversalEvent,
                        None,
                        profiler_chan,
                        f
                    )
                },
                ScriptThreadEventCategory::ImageCacheMsg => time_profile!(
                    ProfilerCategory::ScriptImageCacheMsg,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::NetworkEvent => {
                    time_profile!(ProfilerCategory::ScriptNetworkEvent, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::PortMessage => {
                    time_profile!(ProfilerCategory::ScriptPortMessage, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::Resize => {
                    time_profile!(ProfilerCategory::ScriptResize, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::ScriptEvent => {
                    time_profile!(ProfilerCategory::ScriptEvent, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::SetScrollState => time_profile!(
                    ProfilerCategory::ScriptSetScrollState,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::UpdateReplacedElement => time_profile!(
                    ProfilerCategory::ScriptUpdateReplacedElement,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::StylesheetLoad => time_profile!(
                    ProfilerCategory::ScriptStylesheetLoad,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::SetViewport => {
                    time_profile!(ProfilerCategory::ScriptSetViewport, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::TimerEvent => {
                    time_profile!(ProfilerCategory::ScriptTimerEvent, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::WebSocketEvent => time_profile!(
                    ProfilerCategory::ScriptWebSocketEvent,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::WorkerEvent => {
                    time_profile!(ProfilerCategory::ScriptWorkerEvent, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::WorkletEvent => {
                    time_profile!(ProfilerCategory::ScriptWorkletEvent, None, profiler_chan, f)
                },
                ScriptThreadEventCategory::ServiceWorkerEvent => time_profile!(
                    ProfilerCategory::ScriptServiceWorkerEvent,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::EnterFullscreen => time_profile!(
                    ProfilerCategory::ScriptEnterFullscreen,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::ExitFullscreen => time_profile!(
                    ProfilerCategory::ScriptExitFullscreen,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::PerformanceTimelineTask => time_profile!(
                    ProfilerCategory::ScriptPerformanceEvent,
                    None,
                    profiler_chan,
                    f
                ),
                ScriptThreadEventCategory::Rendering => {
                    time_profile!(ProfilerCategory::ScriptRendering, None, profiler_chan, f)
                },
                #[cfg(feature = "webgpu")]
                ScriptThreadEventCategory::WebGPUMsg => {
                    time_profile!(ProfilerCategory::ScriptWebGPUMsg, None, profiler_chan, f)
                },
            }
        } else {
            f()
        };
        let task_duration = start.elapsed();
        for (doc_id, doc) in self.documents.borrow().iter() {
            if let Some(pipeline_id) = pipeline_id &&
                pipeline_id == doc_id &&
                task_duration.as_nanos() > MAX_TASK_NS
            {
                if opts::get()
                    .debug
                    .is_enabled(DiagnosticsLoggingOption::ProgressiveWebMetrics)
                {
                    println!(
                        "Task took longer than max allowed ({category:?}) {:?}",
                        task_duration.as_nanos()
                    );
                }
                doc.start_tti();
            }
            doc.record_tti_if_necessary();
        }
        value
    }

    fn handle_msg_from_constellation(
        &self,
        msg: ScriptThreadMessage,
        cx: &mut js::context::JSContext,
    ) {
        match msg {
            ScriptThreadMessage::StopDelayingLoadEventsMode(pipeline_id) => {
                self.handle_stop_delaying_load_events_mode(pipeline_id)
            },
            ScriptThreadMessage::NavigateIframe(
                parent_pipeline_id,
                browsing_context_id,
                load_data,
                history_handling,
                target_snapshot_params,
            ) => self.handle_navigate_iframe(
                parent_pipeline_id,
                browsing_context_id,
                load_data,
                history_handling,
                target_snapshot_params,
                cx,
            ),
            ScriptThreadMessage::UnloadDocument(pipeline_id) => {
                self.handle_unload_document(cx, pipeline_id)
            },
            ScriptThreadMessage::ResizeInactive(id, new_size) => {
                self.handle_resize_inactive_msg(id, new_size)
            },
            ScriptThreadMessage::ThemeChange(_, theme) => {
                self.handle_theme_change_msg(theme);
            },
            ScriptThreadMessage::GetDocumentOrigin(pipeline_id, result_sender) => {
                self.handle_get_document_origin(pipeline_id, result_sender);
            },
            ScriptThreadMessage::GetLayoutDebugSnapshot(pipeline_id, result_sender) => {
                self.handle_get_layout_debug_snapshot(pipeline_id, result_sender);
            },
            ScriptThreadMessage::GetTitle(pipeline_id) => self.handle_get_title_msg(pipeline_id),
            ScriptThreadMessage::SetDocumentActivity(pipeline_id, activity) => {
                self.handle_set_document_activity_msg(cx, pipeline_id, activity)
            },
            ScriptThreadMessage::SetThrottled(webview_id, pipeline_id, throttled) => {
                self.handle_set_throttled_msg(webview_id, pipeline_id, throttled)
            },
            ScriptThreadMessage::SetThrottledInContainingIframe(
                _,
                parent_pipeline_id,
                browsing_context_id,
                throttled,
            ) => self.handle_set_throttled_in_containing_iframe_msg(
                parent_pipeline_id,
                browsing_context_id,
                throttled,
            ),
            ScriptThreadMessage::PostMessage {
                target: target_pipeline_id,
                source_webview,
                source_with_ancestry,
                target_origin: origin,
                source_origin,
                data,
            } => self.handle_post_message_msg(
                cx,
                target_pipeline_id,
                source_webview,
                source_with_ancestry,
                origin,
                source_origin,
                *data,
            ),
            ScriptThreadMessage::UpdatePipelineId(
                parent_pipeline_id,
                browsing_context_id,
                webview_id,
                new_pipeline_id,
                reason,
            ) => self.handle_update_pipeline_id(
                parent_pipeline_id,
                browsing_context_id,
                webview_id,
                new_pipeline_id,
                reason,
                cx,
            ),
            ScriptThreadMessage::UpdateHistoryState(pipeline_id, history_state_id, url) => {
                self.handle_update_history_state_msg(cx, pipeline_id, history_state_id, url)
            },
            ScriptThreadMessage::RemoveHistoryStates(pipeline_id, history_states) => {
                self.handle_remove_history_states(cx, pipeline_id, history_states)
            },
            ScriptThreadMessage::FocusDocumentAsPartOfFocusingSteps(
                pipeline_id,
                sequence,
                iframe_browsing_context_id,
            ) => self.handle_focus_document_as_part_of_focusing_steps(
                cx,
                pipeline_id,
                sequence,
                iframe_browsing_context_id,
            ),
            ScriptThreadMessage::UnfocusDocumentAsPartOfFocusingSteps(pipeline_id, sequence) => {
                self.handle_unfocus_document_as_part_of_focusing_steps(cx, pipeline_id, sequence);
            },
            ScriptThreadMessage::FocusDocument(pipeline_id, remote_focus_operation) => {
                self.handle_focus_document(cx, pipeline_id, remote_focus_operation);
            },
            ScriptThreadMessage::WebDriverScriptCommand(pipeline_id, msg) => {
                self.handle_webdriver_msg(pipeline_id, msg, cx)
            },
            ScriptThreadMessage::WebFontLoadFinished(pipeline_id, acknowledgement) => {
                // If the font load did not succeed then this message only serves to bump the script thread
                // so it attempts to resolve the document.fonts.ready promise. This happens as a result
                // of processing this message, so there's nothing more to do.
                if acknowledgement.event() == Some(WebFontLoadEvent::LoadedSuccessfully) {
                    self.handle_web_font_loaded(pipeline_id)
                }
                if let Some(producer_lease_id) = acknowledgement.producer_lease_id() &&
                    let Err(error) = self
                        .document_producer_fence
                        .complete_lease(producer_lease_id)
                {
                    warn!("Ignoring stale web-font producer lease: {error}");
                }
            },
            ScriptThreadMessage::DispatchIFrameLoadEvent {
                target: browsing_context_id,
                parent: parent_id,
                child: child_id,
            } => self.handle_iframe_load_event(parent_id, browsing_context_id, child_id, cx),
            ScriptThreadMessage::DispatchStorageEvent(
                pipeline_id,
                storage,
                url,
                key,
                old_value,
                new_value,
            ) => {
                self.handle_storage_event(pipeline_id, storage, url, key, old_value, new_value, cx)
            },
            ScriptThreadMessage::ReportCSSError(pipeline_id, filename, line, column, msg) => {
                self.handle_css_error_reporting(pipeline_id, filename, line, column, msg)
            },
            ScriptThreadMessage::Reload(pipeline_id) => self.handle_reload(pipeline_id, cx),
            ScriptThreadMessage::Resize(id, size, size_type) => {
                self.handle_resize_message(id, size, size_type);
            },
            ScriptThreadMessage::ExitPipeline(
                webview_id,
                pipeline_id,
                discard_browsing_context,
            ) => {
                self.handle_exit_pipeline_msg(webview_id, pipeline_id, discard_browsing_context, cx)
            },
            ScriptThreadMessage::PaintMetric(
                pipeline_id,
                metric_type,
                metric_value,
                first_reflow,
            ) => self.handle_paint_metric(cx, pipeline_id, metric_type, metric_value, first_reflow),
            ScriptThreadMessage::MediaSessionAction(pipeline_id, action) => {
                self.handle_media_session_action(cx, pipeline_id, action)
            },
            ScriptThreadMessage::SendInputEvent(webview_id, id, event) => {
                self.handle_input_event(webview_id, id, event)
            },
            #[cfg(feature = "webgpu")]
            ScriptThreadMessage::SetWebGPUPort(port) => {
                *self.receivers.webgpu_receiver.borrow_mut() = port.route_preserving_errors();
            },
            ScriptThreadMessage::TickAllAnimations(_webviews) => {
                if renderer_may_drive_rendering(&self.document_clock) {
                    self.set_needs_rendering_update();
                }
            },
            ScriptThreadMessage::NoLongerWaitingOnAsychronousImageUpdates(pipeline_id) => {
                if let Some(document) = self.documents.borrow().find_document(pipeline_id) {
                    document.handle_no_longer_waiting_on_asynchronous_image_updates();
                }
            },
            msg @ ScriptThreadMessage::SpawnPipeline(..) |
            msg @ ScriptThreadMessage::ControlDocumentTime(..) |
            msg @ ScriptThreadMessage::ExitFullScreen(..) |
            msg @ ScriptThreadMessage::ExitScriptThread => {
                panic!("should have handled {:?} already", msg)
            },
            ScriptThreadMessage::SetScrollStates(pipeline_id, scroll_states) => {
                self.handle_set_scroll_states(pipeline_id, scroll_states)
            },
            ScriptThreadMessage::EvaluateJavaScript(
                webview_id,
                pipeline_id,
                evaluation_id,
                script,
            ) => {
                self.handle_evaluate_javascript(webview_id, pipeline_id, evaluation_id, script, cx);
            },
            ScriptThreadMessage::SendImageKeysBatch(pipeline_id, image_keys) => {
                if let Some(window) = self.documents.borrow().find_window(pipeline_id) {
                    window
                        .image_cache()
                        .dispatch_fill_key_cache_with_batch_of_keys(image_keys);
                } else {
                    warn!(
                        "Could not find window corresponding to an image cache to send image keys to pipeline {:?}",
                        pipeline_id
                    );
                }
            },
            ScriptThreadMessage::RefreshCursor(pipeline_id) => {
                self.handle_refresh_cursor(pipeline_id);
            },
            ScriptThreadMessage::PreferencesUpdated(updates) => {
                let mut current_preferences = prefs::get().clone();
                for (name, value) in updates {
                    current_preferences.set_value(&name, value);
                }
                prefs::set(current_preferences);
            },
            ScriptThreadMessage::ForwardKeyboardScroll(pipeline_id, scroll) => {
                if let Some(document) = self.documents.borrow().find_document(pipeline_id) {
                    document.event_handler().do_keyboard_scroll(cx, scroll);
                }
            },
            ScriptThreadMessage::RequestScreenshotReadiness(webview_id, pipeline_id) => {
                self.handle_request_screenshot_readiness(webview_id, pipeline_id, cx);
            },
            ScriptThreadMessage::EmbedderControlResponse(id, response) => {
                self.handle_embedder_control_response(id, response, cx);
            },
            ScriptThreadMessage::SetUserContents(user_content_manager_id, user_contents) => {
                self.user_contents_for_manager_id.borrow_mut().insert(
                    user_content_manager_id,
                    ScriptThreadUserContents::new(user_contents, &self.shared_style_locks),
                );
            },
            ScriptThreadMessage::DestroyUserContentManager(user_content_manager_id) => {
                self.user_contents_for_manager_id
                    .borrow_mut()
                    .remove(&user_content_manager_id);
            },
            ScriptThreadMessage::UpdatePinchZoomInfos(id, pinch_zoom_infos) => {
                self.handle_update_pinch_zoom_infos(cx, id, pinch_zoom_infos);
            },
            ScriptThreadMessage::SetAccessibilityActive(pipeline_id, active, epoch) => {
                self.set_accessibility_active(pipeline_id, active, epoch);
            },
            ScriptThreadMessage::TriggerGarbageCollection => unsafe {
                JS_GC(cx, GCReason::API);
            },
        }
    }

    fn handle_set_scroll_states(&self, pipeline_id: PipelineId, scroll_states: ScrollStateUpdate) {
        let Some(window) = self.documents.borrow().find_window(pipeline_id) else {
            warn!("Received scroll states for closed pipeline {pipeline_id}");
            return;
        };

        self.profile_event(
            ScriptThreadEventCategory::SetScrollState,
            Some(pipeline_id),
            || {
                window
                    .layout_mut()
                    .set_scroll_offsets_from_renderer(&scroll_states.offsets);
            },
        );

        window
            .Document()
            .event_handler()
            .handle_embedder_scroll_event(scroll_states.scrolled_node);
    }

    #[cfg(feature = "webgpu")]
    fn handle_msg_from_webgpu_server(&self, msg: WebGPUMsg, cx: &mut js::context::JSContext) {
        match msg {
            WebGPUMsg::FreeAdapter(id) => self.gpu_id_hub.free_adapter_id(id),
            WebGPUMsg::FreeDevice {
                device_id,
                pipeline_id,
            } => {
                self.gpu_id_hub.free_device_id(device_id);
                if let Some(global) = self.documents.borrow().find_global(pipeline_id) {
                    global.remove_gpu_device(WebGPUDevice(device_id));
                } // page can already be destroyed
            },
            WebGPUMsg::FreeBuffer(id) => self.gpu_id_hub.free_buffer_id(id),
            WebGPUMsg::FreePipelineLayout(id) => self.gpu_id_hub.free_pipeline_layout_id(id),
            WebGPUMsg::FreeComputePipeline(id) => self.gpu_id_hub.free_compute_pipeline_id(id),
            WebGPUMsg::FreeBindGroup(id) => self.gpu_id_hub.free_bind_group_id(id),
            WebGPUMsg::FreeBindGroupLayout(id) => self.gpu_id_hub.free_bind_group_layout_id(id),
            WebGPUMsg::FreeCommandBuffer(id) => self.gpu_id_hub.free_command_buffer_id(id),
            WebGPUMsg::FreeSampler(id) => self.gpu_id_hub.free_sampler_id(id),
            WebGPUMsg::FreeShaderModule(id) => self.gpu_id_hub.free_shader_module_id(id),
            WebGPUMsg::FreeRenderBundle(id) => self.gpu_id_hub.free_render_bundle_id(id),
            WebGPUMsg::FreeRenderPipeline(id) => self.gpu_id_hub.free_render_pipeline_id(id),
            WebGPUMsg::FreeTexture(id) => self.gpu_id_hub.free_texture_id(id),
            WebGPUMsg::FreeTextureView(id) => self.gpu_id_hub.free_texture_view_id(id),
            WebGPUMsg::FreeComputePass(id) => self.gpu_id_hub.free_compute_pass_id(id),
            WebGPUMsg::FreeRenderPass(id) => self.gpu_id_hub.free_render_pass_id(id),
            WebGPUMsg::Exit => {
                *self.receivers.webgpu_receiver.borrow_mut() = crossbeam_channel::never()
            },
            WebGPUMsg::DeviceLost {
                pipeline_id,
                device,
                reason,
                msg,
            } => {
                let global = self.documents.borrow().find_global(pipeline_id).unwrap();
                let _ac = enter_auto_realm(cx, &*global);
                global.gpu_device_lost(device, reason, msg);
            },
            WebGPUMsg::UncapturedError {
                device,
                pipeline_id,
                error,
            } => {
                let global = self.documents.borrow().find_global(pipeline_id).unwrap();
                let _ac = enter_auto_realm(cx, &*global);
                global.handle_uncaptured_gpu_error(device, error);
            },
            _ => {},
        }
    }

    fn handle_msg_from_script(&self, msg: MainThreadScriptMsg, cx: &mut js::context::JSContext) {
        match msg {
            MainThreadScriptMsg::Common(CommonScriptMsg::Task(_, task, pipeline_id, _)) => {
                let global = pipeline_id.and_then(|id| self.documents.borrow().find_global(id));
                match global {
                    None => task.run_box(cx),
                    Some(global) => {
                        let mut realm = enter_auto_realm(cx, &*global);
                        let cx = &mut realm.current_realm();
                        task.run_box(cx)
                    },
                }
            },
            MainThreadScriptMsg::Common(CommonScriptMsg::CollectReports(chan)) => {
                self.collect_reports(cx, chan)
            },
            MainThreadScriptMsg::Common(CommonScriptMsg::ReportCspViolations(
                pipeline_id,
                violations,
            )) => {
                if let Some(global) = self.documents.borrow().find_global(pipeline_id) {
                    let mut realm = enter_auto_realm(cx, &*global);
                    let cx = &mut realm.current_realm();
                    global.run_worker_csp_violation_report_tasks(violations, cx);
                }
            },
            MainThreadScriptMsg::NavigationResponse {
                pipeline_id,
                response,
            } => {
                let (message, producer_guard) = (*response).into_parts();
                self.handle_navigation_response(cx, pipeline_id, message);
                drop(producer_guard);
            },
            MainThreadScriptMsg::WorkletLoaded(pipeline_id) => {
                self.handle_worklet_loaded(pipeline_id)
            },
            MainThreadScriptMsg::RegisterPaintWorklet {
                pipeline_id,
                name,
                properties,
                painter,
            } => self.handle_register_paint_worklet(pipeline_id, name, properties, painter),
            MainThreadScriptMsg::Inactive => {},
            MainThreadScriptMsg::WakeUp => {},
            MainThreadScriptMsg::ForwardEmbedderControlResponseFromFileManager(
                control_id,
                response,
            ) => {
                self.handle_embedder_control_response(control_id, response, cx);
            },
        }
    }

    fn handle_msg_from_devtools(
        &self,
        msg: DevtoolScriptControlMsg,
        cx: &mut js::context::JSContext,
    ) {
        let documents = self.documents.borrow();
        match msg {
            DevtoolScriptControlMsg::GetEventListenerInfo(id, node, reply) => {
                devtools::handle_get_event_listener_info(&self.devtools_state, id, &node, reply)
            },
            DevtoolScriptControlMsg::GetRootNode(id, reply) => {
                devtools::handle_get_root_node(cx, &self.devtools_state, &documents, id, reply)
            },
            DevtoolScriptControlMsg::GetDocumentElement(id, reply) => {
                devtools::handle_get_document_element(
                    cx,
                    &self.devtools_state,
                    &documents,
                    id,
                    reply,
                )
            },
            DevtoolScriptControlMsg::GetStyleSheets(id, reply) => {
                devtools::handle_get_stylesheets(cx, &documents, id, reply);
            },
            DevtoolScriptControlMsg::GetStyleSheetText(id, index, reply) => {
                devtools::handle_get_stylesheet_text(cx, &documents, id, index, reply);
            },
            DevtoolScriptControlMsg::GetChildren(id, node_id, reply) => {
                devtools::handle_get_children(cx, &self.devtools_state, id, &node_id, reply)
            },
            DevtoolScriptControlMsg::GetAttributeStyle(id, node_id, reply) => {
                devtools::handle_get_attribute_style(cx, &self.devtools_state, id, &node_id, reply)
            },
            DevtoolScriptControlMsg::GetStylesheetStyle(id, node_id, matched_rule, reply) => {
                devtools::handle_get_stylesheet_style(
                    cx,
                    &self.devtools_state,
                    &documents,
                    id,
                    &node_id,
                    matched_rule,
                    reply,
                )
            },
            DevtoolScriptControlMsg::GetSelectors(id, node_id, reply) => {
                devtools::handle_get_selectors(
                    cx,
                    &self.devtools_state,
                    &documents,
                    id,
                    &node_id,
                    reply,
                )
            },
            DevtoolScriptControlMsg::GetComputedStyle(id, node_id, reply) => {
                devtools::handle_get_computed_style(cx, &self.devtools_state, id, &node_id, reply)
            },
            DevtoolScriptControlMsg::GetLayout(id, node_id, reply) => {
                devtools::handle_get_layout(cx, &self.devtools_state, id, &node_id, reply)
            },
            DevtoolScriptControlMsg::GetXPath(id, node_id, reply) => {
                devtools::handle_get_xpath(&self.devtools_state, id, &node_id, reply)
            },
            DevtoolScriptControlMsg::GetInnerOrOuterHTML(id, node_id, reply, html_type) => {
                devtools::handle_get_inner_or_outer_html(
                    cx,
                    &self.devtools_state,
                    id,
                    &node_id,
                    reply,
                    html_type,
                )
            },
            DevtoolScriptControlMsg::ModifyAttribute(id, node_id, modifications) => {
                devtools::handle_modify_attribute(
                    cx,
                    &self.devtools_state,
                    &documents,
                    id,
                    &node_id,
                    modifications,
                )
            },
            DevtoolScriptControlMsg::ModifyRule(id, node_id, modifications) => {
                devtools::handle_modify_rule(
                    cx,
                    &self.devtools_state,
                    &documents,
                    id,
                    &node_id,
                    modifications,
                )
            },
            DevtoolScriptControlMsg::WantsLiveNotifications(id, to_send) => {
                match documents.find_window(id) {
                    Some(window) => {
                        window.set_devtools_wants_updates(to_send);
                    },
                    None => warn!("Message sent to closed pipeline {}.", id),
                }
            },
            DevtoolScriptControlMsg::SetTimelineMarkers(id, marker_types, reply) => {
                devtools::handle_set_timeline_markers(&documents, id, marker_types, reply)
            },
            DevtoolScriptControlMsg::DropTimelineMarkers(id, marker_types) => {
                devtools::handle_drop_timeline_markers(&documents, id, marker_types)
            },
            DevtoolScriptControlMsg::RequestAnimationFrame(id, name) => {
                devtools::handle_request_animation_frame(&documents, id, name)
            },
            DevtoolScriptControlMsg::NavigateTo(pipeline_id, url) => {
                self.handle_navigate_to(pipeline_id, url)
            },
            DevtoolScriptControlMsg::GoBack(pipeline_id) => {
                self.handle_traverse_history(pipeline_id, TraversalDirection::Back(1))
            },
            DevtoolScriptControlMsg::GoForward(pipeline_id) => {
                self.handle_traverse_history(pipeline_id, TraversalDirection::Forward(1))
            },
            DevtoolScriptControlMsg::Reload(id) => self.handle_reload(id, cx),
            DevtoolScriptControlMsg::GetCssDatabase(reply) => {
                devtools::handle_get_css_database(reply)
            },
            DevtoolScriptControlMsg::SimulateColorScheme(id, theme) => {
                match documents.find_window(id) {
                    Some(window) => {
                        window.set_theme(theme);
                    },
                    None => warn!("Message sent to closed pipeline {}.", id),
                }
            },
            DevtoolScriptControlMsg::HighlightDomNode(id, node_id) => {
                devtools::handle_highlight_dom_node(
                    &self.devtools_state,
                    &documents,
                    id,
                    node_id.as_deref(),
                )
            },
            DevtoolScriptControlMsg::Eval(code, id, frame_actor_id, reply) => {
                self.debugger_global
                    .fire_eval(cx, code.into(), id, None, frame_actor_id, reply);
            },
            DevtoolScriptControlMsg::GetPossibleBreakpoints(spidermonkey_id, result_sender) => {
                self.debugger_global.fire_get_possible_breakpoints(
                    cx,
                    spidermonkey_id,
                    result_sender,
                );
            },
            DevtoolScriptControlMsg::SetBreakpoint(spidermonkey_id, script_id, offset) => {
                self.debugger_global
                    .fire_set_breakpoint(cx, spidermonkey_id, script_id, offset);
            },
            DevtoolScriptControlMsg::ClearBreakpoint(spidermonkey_id, script_id, offset) => {
                self.debugger_global
                    .fire_clear_breakpoint(cx, spidermonkey_id, script_id, offset);
            },
            DevtoolScriptControlMsg::Interrupt => {
                self.debugger_global.fire_interrupt(cx);
            },
            DevtoolScriptControlMsg::ListFrames(pipeline_id, start, count, result_sender) => {
                self.debugger_global
                    .fire_list_frames(cx, pipeline_id, start, count, result_sender);
            },
            DevtoolScriptControlMsg::GetEnvironment(frame_actor_id, result_sender) => {
                self.debugger_global
                    .fire_get_environment(cx, frame_actor_id, result_sender);
            },
            DevtoolScriptControlMsg::Resume(resume_limit_type, frame_actor_id) => {
                self.debugger_global
                    .fire_resume(cx, resume_limit_type, frame_actor_id);
                self.debugger_paused.set(false);
            },
            DevtoolScriptControlMsg::Blackbox(spidermonkey_id, coverage) => {
                self.debugger_global
                    .fire_blackbox(cx, spidermonkey_id, coverage);
            },
            DevtoolScriptControlMsg::Unblackbox(spidermonkey_id, coverage) => {
                self.debugger_global
                    .fire_unblackbox(cx, spidermonkey_id, coverage);
            },
        }
    }

    /// Enter a nested event loop for debugger pause.
    /// TODO: This should also be called when manual pause is triggered.
    pub(crate) fn enter_debugger_pause_loop(&self) {
        self.debugger_paused.set(true);

        #[allow(unsafe_code)]
        let mut cx = unsafe { js::context::JSContext::from_ptr(js::rust::Runtime::get().unwrap()) };

        while self.debugger_paused.get() {
            match self.receivers.devtools_server_receiver.recv() {
                Ok(Ok(msg)) => self.handle_msg_from_devtools(msg, &mut cx),
                _ => {
                    self.debugger_paused.set(false);
                    break;
                },
            }
        }
    }

    fn handle_msg_from_image_cache(
        &self,
        response: DocumentProducerEnvelope<ImageCacheResponseMessage>,
        cx: &mut js::context::JSContext,
    ) {
        let (response, producer_guard) = response.into_parts();
        match response {
            ImageCacheResponseMessage::NotifyPendingImageLoadStatus(pending_image_response) => {
                let window = self
                    .documents
                    .borrow()
                    .find_window(pending_image_response.pipeline_id);
                if let Some(ref window) = window {
                    window.pending_image_notification(pending_image_response, cx);
                }
            },
            ImageCacheResponseMessage::VectorImageRasterizationComplete(response) => {
                let window = self.documents.borrow().find_window(response.pipeline_id);
                if let Some(ref window) = window {
                    window.handle_image_rasterization_complete_notification(response);
                }
            },
        };
        drop(producer_guard);
    }

    fn handle_webdriver_msg(
        &self,
        pipeline_id: PipelineId,
        msg: WebDriverScriptCommand,
        cx: &mut js::context::JSContext,
    ) {
        let documents = self.documents.borrow();
        match msg {
            WebDriverScriptCommand::AddCookie(params, reply) => {
                webdriver_handlers::handle_add_cookie(&documents, pipeline_id, params, reply)
            },
            WebDriverScriptCommand::DeleteCookies(reply) => {
                webdriver_handlers::handle_delete_cookies(&documents, pipeline_id, reply)
            },
            WebDriverScriptCommand::DeleteCookie(name, reply) => {
                webdriver_handlers::handle_delete_cookie(&documents, pipeline_id, name, reply)
            },
            WebDriverScriptCommand::ElementClear(element_id, reply) => {
                webdriver_handlers::handle_element_clear(
                    cx,
                    &documents,
                    pipeline_id,
                    element_id,
                    reply,
                )
            },
            WebDriverScriptCommand::FindElementsCSSSelector(selector, reply) => {
                webdriver_handlers::handle_find_elements_css_selector(
                    cx,
                    &documents,
                    pipeline_id,
                    selector,
                    reply,
                )
            },
            WebDriverScriptCommand::FindElementsLinkText(selector, partial, reply) => {
                webdriver_handlers::handle_find_elements_link_text(
                    cx,
                    &documents,
                    pipeline_id,
                    selector,
                    partial,
                    reply,
                )
            },
            WebDriverScriptCommand::FindElementsTagName(selector, reply) => {
                webdriver_handlers::handle_find_elements_tag_name(
                    cx,
                    &documents,
                    pipeline_id,
                    selector,
                    reply,
                )
            },
            WebDriverScriptCommand::FindElementsXpathSelector(selector, reply) => {
                webdriver_handlers::handle_find_elements_xpath_selector(
                    cx,
                    &documents,
                    pipeline_id,
                    selector,
                    reply,
                )
            },
            WebDriverScriptCommand::FindElementElementsCSSSelector(selector, element_id, reply) => {
                webdriver_handlers::handle_find_element_elements_css_selector(
                    cx,
                    &documents,
                    pipeline_id,
                    element_id,
                    selector,
                    reply,
                )
            },
            WebDriverScriptCommand::FindElementElementsLinkText(
                selector,
                element_id,
                partial,
                reply,
            ) => webdriver_handlers::handle_find_element_elements_link_text(
                cx,
                &documents,
                pipeline_id,
                element_id,
                selector,
                partial,
                reply,
            ),
            WebDriverScriptCommand::FindElementElementsTagName(selector, element_id, reply) => {
                webdriver_handlers::handle_find_element_elements_tag_name(
                    cx,
                    &documents,
                    pipeline_id,
                    element_id,
                    selector,
                    reply,
                )
            },
            WebDriverScriptCommand::FindElementElementsXPathSelector(
                selector,
                element_id,
                reply,
            ) => webdriver_handlers::handle_find_element_elements_xpath_selector(
                cx,
                &documents,
                pipeline_id,
                element_id,
                selector,
                reply,
            ),
            WebDriverScriptCommand::FindShadowElementsCSSSelector(
                selector,
                shadow_root_id,
                reply,
            ) => webdriver_handlers::handle_find_shadow_elements_css_selector(
                cx,
                &documents,
                pipeline_id,
                shadow_root_id,
                selector,
                reply,
            ),
            WebDriverScriptCommand::FindShadowElementsLinkText(
                selector,
                shadow_root_id,
                partial,
                reply,
            ) => webdriver_handlers::handle_find_shadow_elements_link_text(
                cx,
                &documents,
                pipeline_id,
                shadow_root_id,
                selector,
                partial,
                reply,
            ),
            WebDriverScriptCommand::FindShadowElementsTagName(selector, shadow_root_id, reply) => {
                webdriver_handlers::handle_find_shadow_elements_tag_name(
                    cx,
                    &documents,
                    pipeline_id,
                    shadow_root_id,
                    selector,
                    reply,
                )
            },
            WebDriverScriptCommand::FindShadowElementsXPathSelector(
                selector,
                shadow_root_id,
                reply,
            ) => webdriver_handlers::handle_find_shadow_elements_xpath_selector(
                cx,
                &documents,
                pipeline_id,
                shadow_root_id,
                selector,
                reply,
            ),
            WebDriverScriptCommand::GetElementShadowRoot(element_id, reply) => {
                webdriver_handlers::handle_get_element_shadow_root(
                    &documents,
                    pipeline_id,
                    element_id,
                    reply,
                )
            },
            WebDriverScriptCommand::ElementClick(element_id, reply) => {
                webdriver_handlers::handle_element_click(
                    cx,
                    &documents,
                    pipeline_id,
                    element_id,
                    reply,
                )
            },
            WebDriverScriptCommand::GetKnownElement(element_id, reply) => {
                webdriver_handlers::handle_get_known_element(
                    &documents,
                    pipeline_id,
                    element_id,
                    reply,
                )
            },
            WebDriverScriptCommand::GetKnownWindow(webview_id, reply) => {
                webdriver_handlers::handle_get_known_window(
                    &documents,
                    pipeline_id,
                    webview_id,
                    reply,
                )
            },
            WebDriverScriptCommand::GetKnownShadowRoot(element_id, reply) => {
                webdriver_handlers::handle_get_known_shadow_root(
                    &documents,
                    pipeline_id,
                    element_id,
                    reply,
                )
            },
            WebDriverScriptCommand::GetActiveElement(reply) => {
                webdriver_handlers::handle_get_active_element(&documents, pipeline_id, reply)
            },
            WebDriverScriptCommand::GetComputedRole(node_id, reply) => {
                webdriver_handlers::handle_get_computed_role(
                    &documents,
                    pipeline_id,
                    node_id,
                    reply,
                )
            },
            WebDriverScriptCommand::GetPageSource(reply) => {
                webdriver_handlers::handle_get_page_source(cx, &documents, pipeline_id, reply)
            },
            WebDriverScriptCommand::GetCookies(reply) => {
                webdriver_handlers::handle_get_cookies(&documents, pipeline_id, reply)
            },
            WebDriverScriptCommand::GetCookie(name, reply) => {
                webdriver_handlers::handle_get_cookie(&documents, pipeline_id, name, reply)
            },
            WebDriverScriptCommand::GetElementTagName(node_id, reply) => {
                webdriver_handlers::handle_get_name(&documents, pipeline_id, node_id, reply)
            },
            WebDriverScriptCommand::GetElementAttribute(node_id, name, reply) => {
                webdriver_handlers::handle_get_attribute(
                    cx,
                    &documents,
                    pipeline_id,
                    node_id,
                    name,
                    reply,
                )
            },
            WebDriverScriptCommand::GetElementProperty(node_id, name, reply) => {
                webdriver_handlers::handle_get_property(
                    &documents,
                    pipeline_id,
                    node_id,
                    name,
                    reply,
                    cx,
                )
            },
            WebDriverScriptCommand::GetElementCSS(node_id, name, reply) => {
                webdriver_handlers::handle_get_css(
                    cx,
                    &documents,
                    pipeline_id,
                    node_id,
                    name,
                    reply,
                )
            },
            WebDriverScriptCommand::GetElementRect(node_id, reply) => {
                webdriver_handlers::handle_get_rect(cx, &documents, pipeline_id, node_id, reply)
            },
            WebDriverScriptCommand::ScrollAndGetBoundingClientRect(node_id, reply) => {
                webdriver_handlers::handle_scroll_and_get_bounding_client_rect(
                    cx,
                    &documents,
                    pipeline_id,
                    node_id,
                    reply,
                )
            },
            WebDriverScriptCommand::GetElementText(node_id, reply) => {
                webdriver_handlers::handle_get_text(&documents, pipeline_id, node_id, reply)
            },
            WebDriverScriptCommand::GetElementInViewCenterPoint(node_id, reply) => {
                webdriver_handlers::handle_get_element_in_view_center_point(
                    cx,
                    &documents,
                    pipeline_id,
                    node_id,
                    reply,
                )
            },
            WebDriverScriptCommand::GetParentFrameId(reply) => {
                webdriver_handlers::handle_get_parent_frame_id(&documents, pipeline_id, reply)
            },
            WebDriverScriptCommand::GetBrowsingContextId(webdriver_frame_id, reply) => {
                webdriver_handlers::handle_get_browsing_context_id(
                    &documents,
                    pipeline_id,
                    webdriver_frame_id,
                    reply,
                )
            },
            WebDriverScriptCommand::GetUrl(reply) => {
                webdriver_handlers::handle_get_url(&documents, pipeline_id, reply)
            },
            WebDriverScriptCommand::IsEnabled(element_id, reply) => {
                webdriver_handlers::handle_is_enabled(&documents, pipeline_id, element_id, reply)
            },
            WebDriverScriptCommand::IsSelected(element_id, reply) => {
                webdriver_handlers::handle_is_selected(&documents, pipeline_id, element_id, reply)
            },
            WebDriverScriptCommand::GetTitle(reply) => {
                webdriver_handlers::handle_get_title(&documents, pipeline_id, reply)
            },
            WebDriverScriptCommand::WillSendKeys(
                element_id,
                text,
                strict_file_interactability,
                reply,
            ) => webdriver_handlers::handle_will_send_keys(
                cx,
                &documents,
                pipeline_id,
                element_id,
                text,
                strict_file_interactability,
                reply,
            ),
            WebDriverScriptCommand::AddLoadStatusSender(_, response_sender) => {
                webdriver_handlers::handle_add_load_status_sender(
                    &documents,
                    pipeline_id,
                    response_sender,
                )
            },
            WebDriverScriptCommand::RemoveLoadStatusSender(_) => {
                webdriver_handlers::handle_remove_load_status_sender(&documents, pipeline_id)
            },
            // https://github.com/servo/servo/issues/23535
            // The Script messages need different treatment since the JS script might mutate
            // `self.documents`, which would conflict with the immutable borrow of it that
            // occurs for the rest of the messages.
            // We manually drop the immutable borrow first, and quickly
            // end the borrow of documents to avoid runtime error.
            WebDriverScriptCommand::ExecuteScriptWithCallback(script, reply) => {
                let window = documents.find_window(pipeline_id);
                drop(documents);
                webdriver_handlers::handle_execute_async_script(window, script, reply, cx);
            },
            WebDriverScriptCommand::SetProtocolHandlerAutomationMode(mode) => {
                webdriver_handlers::set_protocol_handler_automation_mode(
                    &documents,
                    pipeline_id,
                    mode,
                )
            },
        }
    }

    /// Batch window resize operations into a single "update the rendering" task,
    /// or, if a load is in progress, set the window size directly.
    pub(crate) fn handle_resize_message(
        &self,
        id: PipelineId,
        viewport_details: ViewportDetails,
        size_type: WindowSizeType,
    ) {
        self.profile_event(ScriptThreadEventCategory::Resize, Some(id), || {
            let window = self.documents.borrow().find_window(id);
            if let Some(ref window) = window {
                window.add_resize_event(viewport_details, size_type);
                return;
            }
            let mut loads = self.incomplete_loads.borrow_mut();
            if let Some(ref mut load) = loads.iter_mut().find(|load| load.pipeline_id == id) {
                load.viewport_details = viewport_details;
            }
        })
    }

    /// Handle changes to the theme, triggering reflow if the theme actually changed.
    fn handle_theme_change_msg(&self, theme: Theme) {
        for (_, document) in self.documents.borrow().iter() {
            document.window().set_theme(theme);
        }
        let mut loads = self.incomplete_loads.borrow_mut();
        for load in loads.iter_mut() {
            load.theme = theme;
        }
    }

    fn handle_get_document_origin(
        &self,
        id: PipelineId,
        result_sender: GenericSender<Option<String>>,
    ) {
        let _ = result_sender.send(
            self.documents
                .borrow()
                .find_document(id)
                .map(|document| document.origin().immutable().ascii_serialization()),
        );
    }

    fn handle_get_layout_debug_snapshot(
        &self,
        id: PipelineId,
        result_sender: GenericCallback<Option<String>>,
    ) {
        let snapshot = self
            .build_cached_layout_debug_snapshot(id)
            .map(|(serialized, _)| serialized);
        let _ = result_sender.send(snapshot);
    }

    /// Serialize Layout's already-cached snapshot without triggering reflow or Paint work.
    fn build_cached_layout_debug_snapshot(&self, id: PipelineId) -> Option<(String, u32)> {
        self.documents
            .borrow()
            .find_document(id)
            .and_then(|document| {
                let snapshot = document.window().layout().debug_snapshot()?;
                let paint_epoch = snapshot.paint_epoch;
                let fragment_tag_ids: FxHashSet<u64> = snapshot
                    .fragments
                    .iter()
                    .filter_map(|fragment| fragment.tag_id)
                    .collect();
                let links: Vec<LayoutDebugLink> = document
                    .upcast::<Node>()
                    .traverse_preorder(ShadowIncluding::Yes)
                    .filter_map(DomRoot::downcast::<HTMLAnchorElement>)
                    .filter_map(|anchor| {
                        let url = anchor.full_href_url_for_user_interface()?;
                        let tag_id = combine_id_with_fragment_type(
                            anchor.upcast::<Node>().to_opaque().id(),
                            FragmentType::FragmentBody,
                        );
                        fragment_tag_ids.contains(&tag_id).then(|| LayoutDebugLink {
                            tag_id,
                            url: url.to_string(),
                        })
                    })
                    .collect();
                let snapshot = LayoutDebugSnapshotWithLinks {
                    snapshot: &snapshot,
                    links: &links,
                    author_semantics: retained_author_semantics(&document, &fragment_tag_ids),
                };
                serde_json::to_string(&snapshot)
                    .inspect_err(|error| {
                        warn!("Could not serialize layout debug snapshot: {error}")
                    })
                    .ok()
                    .map(|serialized| (serialized, paint_epoch))
            })
    }

    // exit_fullscreen creates a new JS promise object, so we need to have entered a realm
    fn handle_exit_fullscreen(&self, id: PipelineId, cx: &mut js::context::JSContext) {
        let document = self.documents.borrow().find_document(id);
        if let Some(document) = document {
            let mut realm = enter_auto_realm(cx, &*document);
            document.exit_fullscreen(&mut realm);
        }
    }

    pub(crate) fn spawn_pipeline(
        &self,
        cx: &mut js::context::JSContext,
        new_pipeline_info: NewPipelineInfo,
    ) {
        self.profile_event(
            ScriptThreadEventCategory::SpawnPipeline,
            Some(new_pipeline_info.new_pipeline_id),
            || {
                self.devtools_state
                    .notify_pipeline_created(new_pipeline_info.new_pipeline_id);

                // Kick off the fetch for the new resource.
                let document_time_origin = self.document_clock.now();
                self.pre_page_load(
                    cx,
                    InProgressLoad::new(new_pipeline_info, document_time_origin),
                );
            },
        );
    }

    fn collect_reports(&self, cx: &mut js::context::JSContext, reports_chan: ReportsChan) {
        let documents = self.documents.borrow();
        let urls = itertools::join(documents.iter().map(|(_, d)| d.url().to_string()), ", ");

        let mut reports = vec![];
        perform_memory_report(|ops| {
            for (_, document) in documents.iter() {
                document
                    .window()
                    .layout()
                    .collect_reports(&mut reports, ops);
            }

            let prefix = format!("url({urls})");
            reports.extend(get_reports(cx, prefix, ops));
        });

        reports_chan.send(ProcessReports::new(reports));
    }

    /// Updates iframe element after a change in visibility
    fn handle_set_throttled_in_containing_iframe_msg(
        &self,
        parent_pipeline_id: PipelineId,
        browsing_context_id: BrowsingContextId,
        throttled: bool,
    ) {
        let iframe = self
            .documents
            .borrow()
            .find_iframe(parent_pipeline_id, browsing_context_id);
        if let Some(iframe) = iframe {
            iframe.set_throttled(throttled);
        }
    }

    fn handle_set_throttled_msg(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        throttled: bool,
    ) {
        // Separate message sent since parent script thread could be different (Iframe of different
        // domain)
        self.senders
            .pipeline_to_constellation_sender
            .send((
                webview_id,
                pipeline_id,
                ScriptToConstellationMessage::SetThrottledComplete(throttled),
            ))
            .unwrap();

        let window = self.documents.borrow().find_window(pipeline_id);
        match window {
            Some(window) => {
                window.set_throttled(throttled);
                return;
            },
            None => {
                let mut loads = self.incomplete_loads.borrow_mut();
                if let Some(ref mut load) = loads
                    .iter_mut()
                    .find(|load| load.pipeline_id == pipeline_id)
                {
                    load.throttled = throttled;
                    return;
                }
            },
        }

        warn!("SetThrottled sent to nonexistent pipeline");
    }

    /// Handles activity change message
    fn handle_set_document_activity_msg(
        &self,
        cx: &mut js::context::JSContext,
        id: PipelineId,
        activity: DocumentActivity,
    ) {
        debug!(
            "Setting activity of {} to be {:?} in {:?}.",
            id,
            activity,
            thread::current().name()
        );

        // If a pipeline transitions to fully active, the next turn of the event
        // loop will release any pending tasks targeting that pipeline. To ensure
        // we always run those as soon as possible, not just whenever we happen to
        // receive another event, we make sure the event loop has an event waiting.
        let _ = self.senders.self_sender.send(MainThreadScriptMsg::Inactive);

        let document = self.documents.borrow().find_document(id);
        if let Some(document) = document {
            document.set_activity(cx, activity);
            return;
        }
        let mut loads = self.incomplete_loads.borrow_mut();
        if let Some(ref mut load) = loads.iter_mut().find(|load| load.pipeline_id == id) {
            load.activity = activity;
            return;
        }
        warn!("change of activity sent to nonexistent pipeline");
    }

    fn handle_focus_document_as_part_of_focusing_steps(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        sequence: FocusSequenceNumber,
        browsing_context_id: Option<BrowsingContextId>,
    ) {
        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            warn!("Unknown {pipeline_id:?} for FocusDocumentAsPartOfFocusingSteps message.");
            return;
        };

        let focus_handler = document.focus_handler();
        if focus_handler.focus_sequence() > sequence {
            debug!(
                "Disregarding the FocusDocumentAsPartOfFocusingSteps message because \
                the contained sequence number is too old ({sequence:?} < {:?})",
                focus_handler.focus_sequence()
            );
            return;
        }

        // This is separate from the next few lines in order to drop the borrow
        // on `document.iframes()`.
        let iframe_element = browsing_context_id.and_then(|browsing_context_id| {
            document
                .iframes()
                .get(browsing_context_id)
                .map(|iframe| iframe.element.as_rooted())
        });
        let focusable_area = iframe_element
            .map(|iframe_element| {
                let kind = iframe_element.upcast::<Element>().focusable_area_kind();
                FocusableArea::IFrameViewport {
                    iframe_element,
                    kind,
                }
            })
            .unwrap_or(FocusableArea::Viewport);

        focus_handler.focus_update_steps(
            cx,
            focusable_area.focus_chain(),
            focus_handler.current_focus_chain(),
            &focusable_area,
        );
    }

    fn handle_focus_document(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        remote_focus_operation: RemoteFocusOperation,
    ) {
        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            warn!("Unknown {pipeline_id:?} for FocusDocument message.");
            return;
        };
        match remote_focus_operation {
            RemoteFocusOperation::Viewport => document.window().Focus(cx),
            RemoteFocusOperation::Sequential(direction, iframe_browsing_context_id) => document
                .focus_handler()
                .sequential_focus_from_another_document(cx, iframe_browsing_context_id, direction),
        }
    }

    fn handle_unfocus_document_as_part_of_focusing_steps(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        sequence: FocusSequenceNumber,
    ) {
        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            warn!("Unknown {pipeline_id:?} for UnfocusDocumentAsPartOfFocusingSteps");
            return;
        };

        // We ignore unfocus requests for top-level `Document`s as they *always* have focus.
        // Note that this does not take into account system focus.
        let window = document.window();
        if window.is_top_level() {
            return;
        }

        let focus_handler = document.focus_handler();
        if focus_handler.focus_sequence() > sequence {
            debug!(
                "Disregarding the Unfocus message because the contained sequence number is \
                too old ({:?} < {:?})",
                sequence,
                focus_handler.focus_sequence()
            );
            return;
        }

        focus_handler.focus_update_steps(
            cx,
            vec![],
            focus_handler.current_focus_chain(),
            &FocusableArea::Viewport,
        );
    }

    #[expect(clippy::too_many_arguments)]
    /// <https://html.spec.whatwg.org/multipage/#window-post-message-steps>
    fn handle_post_message_msg(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        source_webview: WebViewId,
        source_with_ancestry: Vec<BrowsingContextId>,
        origin: Option<ImmutableOrigin>,
        source_origin: ImmutableOrigin,
        data: StructuredSerializedData,
    ) {
        let window = self.documents.borrow().find_window(pipeline_id);
        match window {
            None => warn!("postMessage after target pipeline {} closed.", pipeline_id),
            Some(window) => {
                let mut last = None;
                for browsing_context_id in source_with_ancestry.into_iter().rev() {
                    if let Some(window_proxy) =
                        self.window_proxies.find_window_proxy(browsing_context_id)
                    {
                        last = Some(window_proxy);
                        continue;
                    }
                    let window_proxy = WindowProxy::new_dissimilar_origin(
                        cx,
                        window.upcast::<GlobalScope>(),
                        browsing_context_id,
                        source_webview,
                        last.as_deref(),
                        None,
                        CreatorBrowsingContextInfo::from(last.as_deref(), None),
                    );
                    self.window_proxies
                        .insert(browsing_context_id, &window_proxy);
                    last = Some(window_proxy);
                }

                // Step 8.3: Let source be the WindowProxy object corresponding to
                // incumbentSettings's global object (a Window object).
                let source = last.expect("Source with ancestry should contain at least one bc.");

                // FIXME(#22512): enqueues a task; unnecessary delay.
                window.post_message(origin, source_origin, &source, data)
            },
        }
    }

    fn handle_stop_delaying_load_events_mode(&self, pipeline_id: PipelineId) {
        let window = self.documents.borrow().find_window(pipeline_id);
        if let Some(window) = window {
            match window.undiscarded_window_proxy() {
                Some(window_proxy) => window_proxy.stop_delaying_load_events_mode(),
                None => warn!(
                    "Attempted to take {} of 'delaying-load-events-mode' after having been discarded.",
                    pipeline_id
                ),
            };
        }
    }

    fn handle_unload_document(&self, cx: &mut js::context::JSContext, pipeline_id: PipelineId) {
        let document = self.documents.borrow().find_document(pipeline_id);
        if let Some(document) = document {
            document.unload(cx, false);
        }
    }

    fn handle_update_pipeline_id(
        &self,
        parent_pipeline_id: PipelineId,
        browsing_context_id: BrowsingContextId,
        webview_id: WebViewId,
        new_pipeline_id: PipelineId,
        reason: UpdatePipelineIdReason,
        cx: &mut js::context::JSContext,
    ) {
        let frame_element = self
            .documents
            .borrow()
            .find_iframe(parent_pipeline_id, browsing_context_id);
        let Some(frame_element) = frame_element else {
            return;
        };
        if !frame_element.update_pipeline_id(new_pipeline_id, reason, cx) {
            return;
        };

        let Some(window) = self.documents.borrow().find_window(new_pipeline_id) else {
            return;
        };
        // Ensure that the state of any local window proxies accurately reflects
        // the new pipeline.
        let _ = self.window_proxies.local_window_proxy(
            cx,
            &self.senders,
            &self.documents,
            &window,
            browsing_context_id,
            webview_id,
            Some(parent_pipeline_id),
            // Any local window proxy has already been created, so there
            // is no need to pass along existing opener information that
            // will be discarded.
            None,
        );
    }

    fn handle_update_history_state_msg(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        history_state_id: Option<HistoryStateId>,
        url: ServoUrl,
    ) {
        let Some(window) = self.documents.borrow().find_window(pipeline_id) else {
            return warn!("update history state after pipeline {pipeline_id} closed.",);
        };
        window.History(cx).activate_state(cx, history_state_id, url);
    }

    fn handle_remove_history_states(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        history_states: Vec<HistoryStateId>,
    ) {
        let Some(window) = self.documents.borrow().find_window(pipeline_id) else {
            return warn!("update history state after pipeline {pipeline_id} closed.",);
        };
        window.History(cx).remove_states(history_states);
    }

    /// Window was resized, but this script was not active, so don't reflow yet
    fn handle_resize_inactive_msg(&self, id: PipelineId, new_viewport_details: ViewportDetails) {
        let window = self.documents.borrow().find_window(id)
            .expect("ScriptThread: received a resize msg for a pipeline not in this script thread. This is a bug.");
        window.set_viewport_details(new_viewport_details);
    }

    /// We have received notification that the response associated with a load has completed.
    /// Kick off the document and frame tree creation process using the result.
    fn handle_page_headers_available(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        metadata: Option<&Metadata>,
        origin: MutableOrigin,
        cx: &mut js::context::JSContext,
    ) -> Option<DomRoot<ServoParser>> {
        if self.closed_pipelines.borrow().contains(&pipeline_id) {
            // If the pipeline closed, do not process the headers.
            return None;
        }

        let Some(idx) = self
            .incomplete_loads
            .borrow()
            .iter()
            .position(|load| load.pipeline_id == pipeline_id)
        else {
            unreachable!("Pipeline shouldn't have finished loading.");
        };

        // https://html.spec.whatwg.org/multipage/#process-a-navigate-response
        // 2. If response's status is 204 or 205, then abort these steps.
        //
        // TODO: The specification has been updated and we no longer should abort.
        let is_204_205 = match metadata {
            Some(metadata) => metadata.status.in_range(204..=205),
            _ => false,
        };

        if is_204_205 {
            // If we have an existing window that is being navigated:
            if let Some(window) = self.documents.borrow().find_window(pipeline_id) {
                let window_proxy = window.window_proxy();
                // https://html.spec.whatwg.org/multipage/
                // #navigating-across-documents:delaying-load-events-mode-2
                if window_proxy.parent().is_some() {
                    // The user agent must take this nested browsing context
                    // out of the delaying load events mode
                    // when this navigation algorithm later matures,
                    // or when it terminates (whether due to having run all the steps,
                    // or being canceled, or being aborted), whichever happens first.
                    window_proxy.stop_delaying_load_events_mode();
                }
            }
            self.senders
                .pipeline_to_constellation_sender
                .send((
                    webview_id,
                    pipeline_id,
                    ScriptToConstellationMessage::AbortLoadUrl,
                ))
                .unwrap();
            return None;
        };

        let load = self.incomplete_loads.borrow_mut().remove(idx);
        metadata.map(|meta| self.load(meta, load, origin, cx))
    }

    /// Handles a request for the window title.
    fn handle_get_title_msg(&self, pipeline_id: PipelineId) {
        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            return warn!("Message sent to closed pipeline {pipeline_id}.");
        };
        document.send_title_to_embedder();
    }

    /// Handles a request to exit a pipeline and shut down layout.
    fn handle_exit_pipeline_msg(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        discard_bc: DiscardBrowsingContext,
        cx: &mut js::context::JSContext,
    ) {
        debug!("{pipeline_id}: Starting pipeline exit.");

        // Abort the parser, if any,
        // to prevent any further incoming networking messages from being handled.
        let document = self.documents.borrow_mut().remove(pipeline_id);
        if let Some(document) = document {
            // We should never have a pipeline that's still an incomplete load, but also has a Document.
            debug_assert!(
                !self
                    .incomplete_loads
                    .borrow()
                    .iter()
                    .any(|load| load.pipeline_id == pipeline_id)
            );

            if let Some(parser) = document.get_current_parser() {
                parser.abort(cx);
            }

            debug!("{pipeline_id}: Shutting down layout");
            document.window().layout_mut().exit_now();

            // Clear any active animations and unroot all of the associated DOM objects.
            debug!("{pipeline_id}: Clearing animations");
            document.animations().clear();

            // We discard the browsing context after requesting layout shut down,
            // to avoid running layout on detached iframes.
            let window = document.window();
            if discard_bc == DiscardBrowsingContext::Yes {
                window.discard_browsing_context();
            }

            // Clear the image cache now, instead of waiting for the Window to be
            // garbage collected. See servo/servo#45239.
            window.image_cache().clear();

            debug!("{pipeline_id}: Clearing JavaScript runtime");
            window.clear_js_runtime();
        }

        // Prevent any further work for this Pipeline.
        self.closed_pipelines.borrow_mut().insert(pipeline_id);

        debug!("{pipeline_id}: Sending PipelineExited message to constellation");
        self.senders
            .pipeline_to_constellation_sender
            .send((
                webview_id,
                pipeline_id,
                ScriptToConstellationMessage::PipelineExited,
            ))
            .ok();

        self.paint_api
            .pipeline_exited(webview_id, pipeline_id, PipelineExitSource::Script);

        self.devtools_state.notify_pipeline_exited(pipeline_id);

        debug!("{pipeline_id}: Finished pipeline exit");
    }

    /// Handles a request to exit the script thread and shut down layout.
    fn handle_exit_script_thread_msg(&self, cx: &mut js::context::JSContext) {
        debug!("Exiting script thread.");

        let mut webview_and_pipeline_ids = Vec::new();
        webview_and_pipeline_ids.extend(
            self.incomplete_loads
                .borrow()
                .iter()
                .next()
                .map(|load| (load.webview_id, load.pipeline_id)),
        );
        webview_and_pipeline_ids.extend(
            self.documents
                .borrow()
                .iter()
                .next()
                .map(|(pipeline_id, document)| (document.webview_id(), pipeline_id)),
        );

        for (webview_id, pipeline_id) in webview_and_pipeline_ids {
            self.handle_exit_pipeline_msg(webview_id, pipeline_id, DiscardBrowsingContext::Yes, cx);
        }

        self.background_hang_monitor.unregister();

        // If we're in multiprocess mode, shut-down the IPC router for this process.
        if opts::get().multiprocess {
            debug!("Exiting IPC router thread in script thread.");
            ROUTER.shutdown();
        }

        debug!("Exited script thread.");
    }

    /// Handles animation tick requested during testing.
    pub(crate) fn handle_tick_all_animations_for_testing(id: PipelineId) {
        with_script_thread(|script_thread| {
            let Some(document) = script_thread.documents.borrow().find_document(id) else {
                warn!("Animation tick for tests for closed pipeline {id}.");
                return;
            };
            document.maybe_mark_animating_nodes_as_dirty();
        });
    }

    /// Handles a Web font being loaded. Does nothing if the page no longer exists.
    fn handle_web_font_loaded(&self, pipeline_id: PipelineId) {
        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            warn!("Web font loaded in closed pipeline {}.", pipeline_id);
            return;
        };

        dirty_document_before_unblocking_web_fonts(
            // TODO: This should only dirty nodes that are waiting for a web font to finish loading!
            || document.dirty_all_nodes(),
            || {
                document
                    .window()
                    .font_context()
                    .decrement_count_of_loading_fonts_by_one();
            },
        );
    }

    /// Handles a worklet being loaded by triggering a relayout of the page. Does nothing if the
    /// page no longer exists.
    fn handle_worklet_loaded(&self, pipeline_id: PipelineId) {
        if let Some(document) = self.documents.borrow().find_document(pipeline_id) {
            document.add_restyle_reason(RestyleReason::PaintWorkletLoaded);
        }
    }

    /// Notify a window of a storage event
    #[allow(clippy::too_many_arguments)]
    fn handle_storage_event(
        &self,
        pipeline_id: PipelineId,
        storage_type: WebStorageType,
        url: ServoUrl,
        key: Option<String>,
        old_value: Option<String>,
        new_value: Option<String>,
        cx: &mut js::context::JSContext,
    ) {
        let Some(window) = self.documents.borrow().find_window(pipeline_id) else {
            return warn!("Storage event sent to closed pipeline {pipeline_id}.");
        };

        let storage = match storage_type {
            WebStorageType::Local => window.GetLocalStorage(cx),
            WebStorageType::Session => window.GetSessionStorage(cx),
        };
        let Ok(storage) = storage else {
            return;
        };

        storage.queue_storage_event(url, key, old_value, new_value);
    }

    /// Notify the containing document of a child iframe that has completed loading.
    fn handle_iframe_load_event(
        &self,
        parent_id: PipelineId,
        browsing_context_id: BrowsingContextId,
        child_id: PipelineId,
        cx: &mut js::context::JSContext,
    ) {
        let iframe = self
            .documents
            .borrow()
            .find_iframe(parent_id, browsing_context_id);
        match iframe {
            Some(iframe) => iframe.iframe_load_event_steps(child_id, cx),
            None => warn!("Message sent to closed pipeline {}.", parent_id),
        }
    }

    fn ask_constellation_for_top_level_info(
        &self,
        sender_webview_id: WebViewId,
        sender_pipeline_id: PipelineId,
        browsing_context_id: BrowsingContextId,
    ) -> Option<WebViewId> {
        let (result_sender, result_receiver) = generic_channel::channel().unwrap();
        let msg = ScriptToConstellationMessage::GetTopForBrowsingContext(
            browsing_context_id,
            result_sender,
        );
        self.senders
            .pipeline_to_constellation_sender
            .send((sender_webview_id, sender_pipeline_id, msg))
            .expect("Failed to send to constellation.");
        result_receiver
            .recv()
            .expect("Failed to get top-level id from constellation.")
    }

    /// The entry point to document loading. Defines bindings, sets up the window and document
    /// objects, parses HTML and CSS, and kicks off initial layout.
    fn load(
        &self,
        metadata: &Metadata,
        incomplete: InProgressLoad,
        origin: MutableOrigin,
        cx: &mut js::context::JSContext,
    ) -> DomRoot<ServoParser> {
        let script_to_constellation_chan = ScriptToConstellationChan {
            sender: self.senders.pipeline_to_constellation_sender.clone(),
            webview_id: incomplete.webview_id,
            pipeline_id: incomplete.pipeline_id,
        };

        let final_url = metadata.final_url.clone();
        let _ = script_to_constellation_chan
            .send(ScriptToConstellationMessage::SetFinalUrl(final_url.clone()));

        debug!(
            "ScriptThread: loading {} on pipeline {:?}",
            incomplete.load_data.url, incomplete.pipeline_id
        );

        let font_context = Arc::new(FontContext::new_with_document_producer_fence(
            self.system_font_service.clone(),
            self.paint_api.clone(),
            self.resource_threads.clone(),
            self.document_producer_fence.clone(),
        ));

        let font_resolver = Arc::new(SvgFontResolver {
            context: font_context.clone(),
        });

        let image_cache = self.image_cache_factory.create(
            incomplete.webview_id,
            incomplete.pipeline_id,
            &self.paint_api,
            font_resolver,
        );

        let (user_contents, user_stylesheets) = incomplete
            .user_content_manager_id
            .and_then(|user_content_manager_id| {
                self.user_contents_for_manager_id
                    .borrow()
                    .get(&user_content_manager_id)
                    .map(|script_thread_user_contents| {
                        (
                            script_thread_user_contents.user_scripts.clone(),
                            script_thread_user_contents.user_stylesheets.clone(),
                        )
                    })
            })
            .unwrap_or_default();

        let layout_config = LayoutConfig {
            id: incomplete.pipeline_id,
            webview_id: incomplete.webview_id,
            url: final_url.clone(),
            is_iframe: incomplete.parent_info.is_some(),
            script_chan: self.senders.constellation_sender.clone(),
            image_cache: image_cache.clone(),
            font_context: font_context.clone(),
            time_profiler_chan: self.senders.time_profiler_sender.clone(),
            paint_api: self.paint_api.clone(),
            viewport_details: incomplete.viewport_details,
            user_stylesheets,
            theme: incomplete.theme,
            embedder_chan: self.senders.pipeline_to_embedder_sender.clone(),
        };

        // Create the window and document objects.
        let window = Window::new(
            cx,
            incomplete.webview_id,
            self.js_runtime.clone(),
            self.senders.self_sender.clone(),
            self.layout_factory.create(layout_config),
            font_context,
            self.senders.image_cache_sender.clone(),
            self.resource_threads.clone(),
            self.storage_threads.clone(),
            #[cfg(feature = "bluetooth")]
            self.senders.bluetooth_sender.clone(),
            self.senders.memory_profiler_sender.clone(),
            self.senders.time_profiler_sender.clone(),
            self.senders.devtools_server_sender.clone(),
            self.senders.pipeline_to_constellation_sender.clone(),
            self.senders.pipeline_to_embedder_sender.clone(),
            self.senders.constellation_sender.clone(),
            incomplete.pipeline_id,
            incomplete.parent_info,
            incomplete.viewport_details,
            origin.clone(),
            final_url.clone(),
            // TODO(37417): Set correct top-level URL here. Currently, we only specify the
            // url of the current window. However, in case this is an iframe, we should
            // pass in the URL from the frame that includes the iframe (which potentially
            // is another nested iframe in a frame).
            final_url.clone(),
            incomplete.navigation_start,
            incomplete.document_time_origin,
            self.webgl_chan.as_ref().map(|chan| chan.channel()),
            #[cfg(feature = "webxr")]
            self.webxr_registry.clone(),
            self.paint_api.clone(),
            self.unminify_js,
            self.unminify_css,
            self.local_script_source.clone(),
            user_contents,
            self.player_context.clone(),
            #[cfg(feature = "webgpu")]
            self.gpu_id_hub.clone(),
            incomplete.load_data.inherited_secure_context,
            incomplete.theme,
            self.this.clone(),
        );
        if self.senders.devtools_server_sender.is_some() {
            self.debugger_global.fire_add_debuggee(
                cx,
                window.upcast(),
                incomplete.pipeline_id,
                None,
            );
        }

        let mut realm = enter_auto_realm(cx, &*window);
        let cx = &mut realm;

        // https://html.spec.whatwg.org/multipage/#resource-metadata-management
        // > The Document's source file's last modification date and time must be derived from
        // > relevant features of the networking protocols used, e.g.
        // > from the value of the HTTP `Last-Modified` header of the document,
        // > or from metadata in the file system for local files.
        // > If the last modification date and time are not known,
        // > the attribute must return the current date and time in the above format.
        let last_modified = metadata.headers.as_ref().and_then(|headers| {
            headers.typed_get::<LastModified>().map(|tm| {
                let tm: SystemTime = tm.into();
                let local_time: DateTime<Local> = tm.into();
                local_time.format("%m/%d/%Y %H:%M:%S").to_string()
            })
        });

        let loader = DocumentLoader::new_with_threads(
            self.resource_threads.clone(),
            Some(final_url.clone()),
            self.document_producer_fence.clone(),
        );

        let content_type: Option<Mime> = metadata
            .content_type
            .clone()
            .map(Serde::into_inner)
            .map(Mime::from_ct);
        let encoding_hint_from_content_type = content_type
            .as_ref()
            .and_then(|mime| mime.get_parameter(CHARSET))
            .and_then(|charset| Encoding::for_label(charset.as_bytes()));

        let is_html_document = match content_type {
            Some(ref mime) if mime.type_ == APPLICATION && mime.has_suffix("xml") => {
                IsHTMLDocument::NonHTMLDocument
            },

            Some(ref mime) if mime.matches(TEXT, XML) || mime.matches(APPLICATION, XML) => {
                IsHTMLDocument::NonHTMLDocument
            },
            _ => IsHTMLDocument::HTMLDocument,
        };

        let referrer = metadata
            .referrer
            .as_ref()
            .map(|referrer| referrer.clone().into_string());

        let is_initial_about_blank = final_url.as_str() == "about:blank";

        let document = Document::new(
            cx,
            &window,
            HasBrowsingContext::Yes,
            Some(final_url.clone()),
            incomplete.load_data.about_base_url,
            origin,
            is_html_document,
            content_type,
            last_modified,
            incomplete.activity,
            DocumentSource::FromParser,
            loader,
            referrer,
            Some(metadata.status.raw_code()),
            incomplete.canceller,
            is_initial_about_blank,
            true,
            incomplete.load_data.inherited_insecure_requests_policy,
            incomplete.load_data.has_trustworthy_ancestor_origin,
            self.custom_element_reaction_stack.clone(),
            incomplete.load_data.creation_sandboxing_flag_set,
            incomplete.pipeline_id,
            image_cache,
        );

        let referrer_policy = metadata
            .headers
            .as_deref()
            .and_then(|h| h.typed_get::<ReferrerPolicyHeader>())
            .into();
        document.set_referrer_policy(referrer_policy);

        let refresh_header = metadata.headers.as_deref().and_then(|h| h.get(REFRESH));
        if let Some(refresh_val) = refresh_header {
            // There are tests that this header handles Unicode code points
            document.shared_declarative_refresh_steps(
                refresh_val.as_bytes(),
                /* from_meta_element */ false,
            );
        }

        document.set_ready_state(cx, DocumentReadyState::Loading);

        self.documents
            .borrow_mut()
            .insert(incomplete.pipeline_id, &document);

        window.init_document(&document);

        // Initialize the browsing context for the window.
        let window_proxy = self.window_proxies.local_window_proxy(
            cx,
            &self.senders,
            &self.documents,
            &window,
            incomplete.browsing_context_id,
            incomplete.webview_id,
            incomplete.parent_info,
            incomplete.opener,
        );
        if window_proxy.parent().is_some() {
            // https://html.spec.whatwg.org/multipage/#navigating-across-documents:delaying-load-events-mode-2
            // The user agent must take this nested browsing context
            // out of the delaying load events mode
            // when this navigation algorithm later matures.
            window_proxy.stop_delaying_load_events_mode();
        }
        window.init_window_proxy(&window_proxy);

        // For any similar-origin iframe, ensure that the contentWindow/contentDocument
        // APIs resolve to the new window/document as soon as parsing starts.
        if let Some(frame) = window_proxy
            .frame_element()
            .and_then(|e| e.downcast::<HTMLIFrameElement>())
        {
            let parent_pipeline = frame.global().pipeline_id();
            self.handle_update_pipeline_id(
                parent_pipeline,
                window_proxy.browsing_context_id(),
                window_proxy.webview_id(),
                incomplete.pipeline_id,
                UpdatePipelineIdReason::Navigation,
                cx,
            );
        }

        self.senders
            .pipeline_to_constellation_sender
            .send((
                incomplete.webview_id,
                incomplete.pipeline_id,
                ScriptToConstellationMessage::ActivateDocument,
            ))
            .unwrap();

        // Notify devtools that a new script global exists.
        let incomplete_browsing_context_id: BrowsingContextId = incomplete.webview_id.into();
        let is_top_level_global = incomplete_browsing_context_id == incomplete.browsing_context_id;
        self.notify_devtools(
            document.Title(),
            final_url.clone(),
            is_top_level_global,
            (
                incomplete.browsing_context_id,
                incomplete.pipeline_id,
                None,
                incomplete.webview_id,
            ),
        );

        document.set_navigation_start(incomplete.navigation_start);

        if is_html_document == IsHTMLDocument::NonHTMLDocument {
            ServoParser::parse_xml_document(
                cx,
                &document,
                None,
                final_url,
                encoding_hint_from_content_type,
            );
        } else {
            ServoParser::parse_html_document(
                cx,
                &document,
                None,
                final_url,
                encoding_hint_from_content_type,
                incomplete.load_data.container_document_encoding,
            );
        }

        if incomplete.activity == DocumentActivity::FullyActive {
            window.resume(cx);
        } else {
            window.suspend(cx);
        }

        if incomplete.throttled {
            window.set_throttled(true);
        }

        document.get_current_parser().unwrap()
    }

    fn notify_devtools(
        &self,
        title: DOMString,
        url: ServoUrl,
        is_top_level_global: bool,
        (browsing_context_id, pipeline_id, worker_id, webview_id): (
            BrowsingContextId,
            PipelineId,
            Option<WorkerId>,
            WebViewId,
        ),
    ) {
        if let Some(ref chan) = self.senders.devtools_server_sender {
            let page_info = DevtoolsPageInfo {
                title: String::from(title),
                url,
                is_top_level_global,
                is_service_worker: false,
            };
            chan.send(ScriptToDevtoolsControlMsg::NewGlobal(
                (browsing_context_id, pipeline_id, worker_id, webview_id),
                self.senders.devtools_client_to_script_thread_sender.clone(),
                page_info.clone(),
            ))
            .unwrap();

            let state = NavigationState::Stop(pipeline_id, page_info);
            let _ = chan.send(ScriptToDevtoolsControlMsg::Navigate(
                browsing_context_id,
                state,
            ));
        }
    }

    /// Queue input events for later dispatching as part of a `update_the_rendering` task.
    fn handle_input_event(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        event: ConstellationInputEvent,
    ) {
        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            warn!("Input event sent to closed pipeline {pipeline_id}.");
            let _ = self
                .senders
                .pipeline_to_embedder_sender
                .send(EmbedderMsg::InputEventsHandled(
                    webview_id,
                    vec![InputEventOutcome {
                        id: event.event.id,
                        result: Default::default(),
                    }],
                ));
            return;
        };
        document.event_handler().note_pending_input_event(event);
    }

    /// See the docs for [`ScriptThreadMessage::SetAccessibilityActive`].
    fn set_accessibility_active(&self, pipeline_id: PipelineId, active: bool, epoch: Epoch) {
        if !(pref!(accessibility_enabled)) {
            return;
        }

        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            if active {
                error!("Trying to set accessibility active on stale document: {pipeline_id}");
            }
            return;
        };

        document
            .window()
            .layout()
            .set_accessibility_active(active, epoch);
    }

    /// Handle a "navigate an iframe" message from the constellation.
    fn handle_navigate_iframe(
        &self,
        parent_pipeline_id: PipelineId,
        browsing_context_id: BrowsingContextId,
        load_data: LoadData,
        history_handling: NavigationHistoryBehavior,
        target_snapshot_params: TargetSnapshotParams,
        cx: &mut js::context::JSContext,
    ) {
        let iframe = self
            .documents
            .borrow()
            .find_iframe(parent_pipeline_id, browsing_context_id);
        if let Some(iframe) = iframe {
            iframe.navigate_or_reload_child_browsing_context(
                load_data,
                history_handling,
                ProcessingMode::NotFirstTime,
                target_snapshot_params,
                cx,
            );
        }
    }

    /// Turn javascript: URL into JS code to eval, according to the steps in
    /// <https://html.spec.whatwg.org/multipage/#evaluate-a-javascript:-url>
    /// Returns the evaluated body, if available.
    fn eval_js_url(
        cx: &mut js::context::JSContext,
        global_scope: &GlobalScope,
        url: &ServoUrl,
    ) -> Option<String> {
        // Step 1. Let urlString be the result of running the URL serializer on url.
        // Step 2. Let encodedScriptSource be the result of removing the leading "javascript:" from urlString.
        let encoded = &url[Position::AfterScheme..][1..];

        // // Step 3. Let scriptSource be the UTF-8 decoding of the percent-decoding of encodedScriptSource.
        let script_source = percent_decode(encoded.as_bytes()).decode_utf8_lossy();

        // Step 4. Let settings be targetNavigable's active document's relevant settings object.
        // Step 5. Let baseURL be settings's API base URL.
        // Step 6. Let script be the result of creating a classic script given scriptSource, settings, baseURL, and the default script fetch options.
        // Note: these steps are handled by `evaluate_js_on_global`.
        let mut realm = enter_auto_realm(cx, global_scope);
        let cx = &mut realm.current_realm();

        rooted!(&in(cx) let mut jsval = UndefinedValue());
        // Step 7. Let evaluationStatus be the result of running the classic script script.
        let evaluation_status = global_scope.evaluate_js_on_global(
            cx,
            script_source,
            "",
            Some(IntroductionType::JAVASCRIPT_URL),
            Some(jsval.handle_mut()),
        );

        // Step 9. If evaluationStatus is a normal completion, and evaluationStatus.[[Value]]
        //   is a String, then set result to evaluationStatus.[[Value]].
        // Step 10. Otherwise, return null.
        if evaluation_status.is_err() || !jsval.get().is_string() {
            return None;
        }

        let strval = DOMString::safe_from_jsval(cx, jsval.handle(), StringificationBehavior::Empty);
        match strval {
            Ok(ConversionResult::Success(s)) => {
                // Step 11. Let response be a new response with
                // the UTF-8 encoding of result, as a body.
                Some(String::from(s))
            },
            _ => unreachable!("Couldn't get a string from a JS string??"),
        }
    }

    /// Instructs the constellation to fetch the document that will be loaded. Stores the InProgressLoad
    /// argument until a notification is received that the fetch is complete.
    #[servo_tracing::instrument(skip_all)]
    fn pre_page_load(&self, cx: &mut js::context::JSContext, mut incomplete: InProgressLoad) {
        let url_str = incomplete.load_data.url.as_str();
        if url_str == "about:blank" || incomplete.load_data.js_eval_result.is_some() {
            self.start_synchronous_page_load(cx, incomplete);
            return;
        }
        if url_str == "about:srcdoc" {
            self.page_load_about_srcdoc(cx, incomplete);
            return;
        }

        let context = ParserContext::new(
            incomplete.webview_id,
            incomplete.pipeline_id,
            incomplete.load_data.url.clone(),
            incomplete.load_data.creation_sandboxing_flag_set,
            incomplete.parent_info,
            incomplete.target_snapshot_params,
            incomplete.load_data.load_origin.clone(),
        );
        self.incomplete_parser_contexts
            .0
            .borrow_mut()
            .push((incomplete.pipeline_id, context));

        let request_builder = incomplete.request_builder();
        incomplete.canceller = FetchCanceller::new(
            request_builder.id,
            false,
            self.resource_threads.core_thread.clone(),
        );
        NavigationListener::new(request_builder, self.senders.self_sender.clone()).initiate_fetch(
            &self.resource_threads.core_thread,
            None,
            &self.document_producer_fence,
        );
        self.incomplete_loads.borrow_mut().push(incomplete);
    }

    fn handle_navigation_response(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        message: FetchResponseMsg,
    ) {
        if let Some(metadata) = NavigationListener::http_redirect_metadata(&message) {
            self.handle_navigation_redirect(pipeline_id, metadata);
            return;
        };

        match message {
            FetchResponseMsg::ProcessResponse(request_id, metadata) => {
                self.handle_fetch_metadata(cx, pipeline_id, request_id, metadata)
            },
            FetchResponseMsg::ProcessResponseChunk(request_id, chunk) => {
                self.handle_fetch_chunk(cx, pipeline_id, request_id, chunk.0)
            },
            FetchResponseMsg::ProcessResponseEOF(request_id, eof, timing) => {
                self.handle_fetch_eof(cx, pipeline_id, request_id, eof, timing)
            },
            FetchResponseMsg::ProcessCspViolations(request_id, violations) => {
                self.handle_csp_violations(cx, pipeline_id, request_id, violations)
            },
            FetchResponseMsg::ProcessRequestBody(..) => {},
            FetchResponseMsg::ProcessContentLength(_request_id, _size) => {},
        }
    }

    fn handle_fetch_metadata(
        &self,
        cx: &mut js::context::JSContext,
        id: PipelineId,
        request_id: RequestId,
        fetch_metadata: Result<FetchMetadata, NetworkError>,
    ) {
        match fetch_metadata {
            Ok(_) => (),
            Err(NetworkError::Crash(..)) => (),
            Err(ref e) => {
                warn!("Network error: {:?}", e);
            },
        };

        let mut incomplete_parser_contexts = self.incomplete_parser_contexts.0.borrow_mut();
        let parser = incomplete_parser_contexts
            .iter_mut()
            .find(|&&mut (pipeline_id, _)| pipeline_id == id);
        if let Some(&mut (_, ref mut ctxt)) = parser {
            ctxt.process_response(cx, request_id, fetch_metadata);
        }
    }

    fn handle_fetch_chunk(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        request_id: RequestId,
        chunk: Vec<u8>,
    ) {
        let mut incomplete_parser_contexts = self.incomplete_parser_contexts.0.borrow_mut();
        let parser = incomplete_parser_contexts
            .iter_mut()
            .find(|&&mut (parser_pipeline_id, _)| parser_pipeline_id == pipeline_id);
        if let Some(&mut (_, ref mut ctxt)) = parser {
            ctxt.process_response_chunk(cx, request_id, chunk);
        }
    }

    #[expect(clippy::redundant_clone, reason = "False positive")]
    fn handle_fetch_eof(
        &self,
        cx: &mut js::context::JSContext,
        id: PipelineId,
        request_id: RequestId,
        eof: Result<(), NetworkError>,
        timing: ResourceFetchTiming,
    ) {
        let idx = self
            .incomplete_parser_contexts
            .0
            .borrow()
            .iter()
            .position(|&(pipeline_id, _)| pipeline_id == id);

        if let Some(idx) = idx {
            let (_, context) = self.incomplete_parser_contexts.0.borrow_mut().remove(idx);

            // we need to register an iframe entry to the performance timeline if present
            if let Some(window_proxy) = context
                .get_document()
                .and_then(|document| document.browsing_context()) &&
                let Some(frame_element) = window_proxy.frame_element()
            {
                let iframe_ctx = IframeContext::new(
                    frame_element
                        .downcast::<HTMLIFrameElement>()
                        .expect("WindowProxy::frame_element should be an HTMLIFrameElement"),
                );

                // submit_timing will only accept timing that is of type ResourceTimingType::Resource
                let mut resource_timing = timing.clone();
                resource_timing.timing_type = ResourceTimingType::Resource;
                submit_timing(cx, &iframe_ctx, &eof, &resource_timing);
            }

            context.process_response_eof(cx, request_id, eof, timing);
        }
    }

    fn handle_csp_violations(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        _request_id: RequestId,
        violations: Vec<Violation>,
    ) {
        let mut incomplete_parser_contexts = self.incomplete_parser_contexts.0.borrow_mut();
        let parser = incomplete_parser_contexts
            .iter_mut()
            .find(|&&mut (parser_pipeline_id, _)| parser_pipeline_id == pipeline_id);
        let Some(&mut (_, ref mut ctxt)) = parser else {
            return;
        };
        // We need to report violations for navigations in iframes in the parent page
        let pipeline_id = ctxt.parent_info().unwrap_or(pipeline_id);
        if let Some(global) = self.documents.borrow().find_global(pipeline_id) {
            global.report_csp_violations(cx, violations, None, None);
        }
    }

    fn handle_navigation_redirect(&self, id: PipelineId, metadata: &Metadata) {
        // TODO(mrobinson): This tries to accomplish some steps from
        // <https://html.spec.whatwg.org/multipage/#process-a-navigate-fetch>, but it's
        // very out of sync with the specification.
        assert!(metadata.location_url.is_some());

        let mut incomplete_loads = self.incomplete_loads.borrow_mut();
        let Some(incomplete_load) = incomplete_loads
            .iter_mut()
            .find(|incomplete_load| incomplete_load.pipeline_id == id)
        else {
            return;
        };

        // Update the `url_list` of the incomplete load to track all redirects. This will be reflected
        // in the new `RequestBuilder` as well.
        incomplete_load.url_list.push(metadata.final_url.clone());

        let mut request_builder = incomplete_load.request_builder();
        request_builder.referrer = metadata
            .referrer
            .clone()
            .map(Referrer::ReferrerUrl)
            .unwrap_or(Referrer::NoReferrer);
        request_builder.referrer_policy = metadata.referrer_policy;
        request_builder.origin = request_builder
            .client
            .as_ref()
            .expect("Must have a client during redirect")
            .origin
            .clone();

        let headers = metadata
            .headers
            .as_ref()
            .map(|headers| headers.clone().into_inner())
            .unwrap_or_default();

        let response_init = Some(ResponseInit {
            url: metadata.final_url.clone(),
            location_url: metadata.location_url.clone(),
            headers,
            referrer: metadata.referrer.clone(),
            status_code: metadata
                .status
                .try_code()
                .map(|code| code.as_u16())
                .unwrap_or(200),
        });

        incomplete_load.canceller = FetchCanceller::new(
            request_builder.id,
            false,
            self.resource_threads.core_thread.clone(),
        );
        NavigationListener::new(request_builder, self.senders.self_sender.clone()).initiate_fetch(
            &self.resource_threads.core_thread,
            response_init,
            &self.document_producer_fence,
        );
    }

    /// Synchronously fetch a page with fixed content. Stores the `InProgressLoad`
    /// argument until a notification is received that the fetch is complete.
    fn start_synchronous_page_load(
        &self,
        cx: &mut js::context::JSContext,
        mut incomplete: InProgressLoad,
    ) {
        let mut context = ParserContext::new(
            incomplete.webview_id,
            incomplete.pipeline_id,
            incomplete.load_data.url.clone(),
            incomplete.load_data.creation_sandboxing_flag_set,
            incomplete.parent_info,
            incomplete.target_snapshot_params,
            incomplete.load_data.load_origin.clone(),
        );

        let mut meta = Metadata::default(incomplete.load_data.url.clone());
        meta.set_content_type(Some(&mime::TEXT_HTML));
        meta.set_referrer_policy(incomplete.load_data.referrer_policy);

        // If this page load is the result of a javascript scheme url, map
        // the evaluation result into a response.
        let chunk = match incomplete.load_data.js_eval_result {
            Some(ref mut content) => std::mem::take(content),
            None => String::new(),
        };

        let policy_container = incomplete.load_data.policy_container.clone();
        let about_base_url = incomplete.load_data.about_base_url.clone();
        self.incomplete_loads.borrow_mut().push(incomplete);

        let dummy_request_id = RequestId::default();
        context.process_response(cx, dummy_request_id, Ok(FetchMetadata::Unfiltered(meta)));
        context.set_policy_container(policy_container.as_ref());
        context.set_about_base_url(about_base_url);
        context.process_response_chunk(cx, dummy_request_id, chunk.into());
        context.process_response_eof(
            cx,
            dummy_request_id,
            Ok(()),
            ResourceFetchTiming::new(ResourceTimingType::None),
        );
    }

    /// Synchronously parse a srcdoc document from a giving HTML string.
    fn page_load_about_srcdoc(
        &self,
        cx: &mut js::context::JSContext,
        mut incomplete: InProgressLoad,
    ) {
        let url = ServoUrl::parse("about:srcdoc").unwrap();
        let mut meta = Metadata::default(url.clone());
        meta.set_content_type(Some(&mime::TEXT_HTML));
        meta.set_referrer_policy(incomplete.load_data.referrer_policy);

        let srcdoc = std::mem::take(&mut incomplete.load_data.srcdoc);
        let chunk = srcdoc.into_bytes();

        let policy_container = incomplete.load_data.policy_container.clone();
        let creation_sandboxing_flag_set = incomplete.load_data.creation_sandboxing_flag_set;

        let webview_id = incomplete.webview_id;
        let pipeline_id = incomplete.pipeline_id;
        let parent_info = incomplete.parent_info;
        let about_base_url = incomplete.load_data.about_base_url.clone();
        let target_snapshot_params = incomplete.target_snapshot_params;
        let load_origin = incomplete.load_data.load_origin.clone();
        self.incomplete_loads.borrow_mut().push(incomplete);

        let mut context = ParserContext::new(
            webview_id,
            pipeline_id,
            url,
            creation_sandboxing_flag_set,
            parent_info,
            target_snapshot_params,
            load_origin,
        );
        let dummy_request_id = RequestId::default();

        context.process_response(cx, dummy_request_id, Ok(FetchMetadata::Unfiltered(meta)));
        context.set_policy_container(policy_container.as_ref());
        context.set_about_base_url(about_base_url);
        context.process_response_chunk(cx, dummy_request_id, chunk);
        context.process_response_eof(
            cx,
            dummy_request_id,
            Ok(()),
            ResourceFetchTiming::new(ResourceTimingType::None),
        );
    }

    fn handle_css_error_reporting(
        &self,
        pipeline_id: PipelineId,
        filename: String,
        line: u32,
        column: u32,
        msg: String,
    ) {
        let Some(ref sender) = self.senders.devtools_server_sender else {
            return;
        };

        if let Some(window) = self.documents.borrow().find_window(pipeline_id) &&
            window.live_devtools_updates()
        {
            let css_error = CSSError {
                filename,
                line,
                column,
                msg,
            };
            let message = ScriptToDevtoolsControlMsg::ReportCSSError(pipeline_id, css_error);
            sender.send(message).unwrap();
        }
    }

    fn handle_navigate_to(&self, pipeline_id: PipelineId, url: ServoUrl) {
        // The constellation only needs to know the WebView ID for navigation,
        // but actors don't keep track of it. Infer WebView ID from pipeline ID instead.
        if let Some(document) = self.documents.borrow().find_document(pipeline_id) {
            self.senders
                .pipeline_to_constellation_sender
                .send((
                    document.webview_id(),
                    pipeline_id,
                    ScriptToConstellationMessage::LoadUrl(
                        LoadData::new_for_new_unrelated_webview(url),
                        NavigationHistoryBehavior::Push,
                        TargetSnapshotParams::default(),
                    ),
                ))
                .unwrap();
        }
    }

    fn handle_traverse_history(&self, pipeline_id: PipelineId, direction: TraversalDirection) {
        // The constellation only needs to know the WebView ID for navigation,
        // but actors don't keep track of it. Infer WebView ID from pipeline ID instead.
        if let Some(document) = self.documents.borrow().find_document(pipeline_id) {
            self.senders
                .pipeline_to_constellation_sender
                .send((
                    document.webview_id(),
                    pipeline_id,
                    ScriptToConstellationMessage::TraverseHistory(direction),
                ))
                .unwrap();
        }
    }

    fn handle_reload(&self, pipeline_id: PipelineId, cx: &mut js::context::JSContext) {
        let window = self.documents.borrow().find_window(pipeline_id);
        if let Some(window) = window {
            window.Location(cx).reload_without_origin_check(cx);
        }
    }

    fn handle_paint_metric(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        metric_type: ProgressiveWebMetricType,
        metric_value: PaintMetricTime,
        first_reflow: bool,
    ) {
        match self.documents.borrow().find_document(pipeline_id) {
            Some(document) => {
                document.handle_paint_metric(cx, metric_type, metric_value, first_reflow)
            },
            None => warn!(
                "Received paint metric ({metric_type:?}) for unknown document: {pipeline_id:?}"
            ),
        }
    }

    fn handle_media_session_action(
        &self,
        cx: &mut js::context::JSContext,
        pipeline_id: PipelineId,
        action: MediaSessionActionType,
    ) {
        if let Some(window) = self.documents.borrow().find_window(pipeline_id) {
            let media_session = window.Navigator(cx).MediaSession(cx);
            media_session.handle_action(cx, action);
        } else {
            warn!("No MediaSession for this pipeline ID");
        };
    }

    pub(crate) fn enqueue_microtask(cx: &js::context::JSContext, job: Microtask) {
        with_script_thread(|script_thread| {
            script_thread.microtask_queue.enqueue(cx, job);
        });
    }

    pub(crate) fn perform_a_microtask_checkpoint(&self, cx: &mut js::context::JSContext) {
        // Only perform the checkpoint if we're not shutting down.
        if self.can_continue_running_inner() {
            let globals = self
                .documents
                .borrow()
                .iter()
                .map(|(_id, document)| DomRoot::from_ref(document.window().upcast()))
                .collect();

            let result = self.microtask_queue.checkpoint(
                cx,
                |id| self.documents.borrow().find_global(id),
                globals,
            );
            advance_document_producer_checkpoint_after_microtasks(
                &self.document_producer_checkpoint,
                result,
            );
        }
    }

    fn handle_evaluate_javascript(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        evaluation_id: JavaScriptEvaluationId,
        script: String,
        cx: &mut js::context::JSContext,
    ) {
        let Some(window) = self.documents.borrow().find_window(pipeline_id) else {
            let _ = self.senders.pipeline_to_constellation_sender.send((
                webview_id,
                pipeline_id,
                ScriptToConstellationMessage::FinishJavaScriptEvaluation(
                    evaluation_id,
                    Err(JavaScriptEvaluationError::WebViewNotReady),
                ),
            ));
            return;
        };

        let global_scope = window.as_global_scope();
        let mut realm = enter_auto_realm(cx, global_scope);
        let cx = &mut realm.current_realm();

        rooted!(&in(cx) let mut return_value = UndefinedValue());
        if let Err(err) = global_scope.evaluate_js_on_global(
            cx,
            script.into(),
            "",
            None, // No known `introductionType` for JS code from embedder
            Some(return_value.handle_mut()),
        ) {
            _ = self.senders.pipeline_to_constellation_sender.send((
                webview_id,
                pipeline_id,
                ScriptToConstellationMessage::FinishJavaScriptEvaluation(evaluation_id, Err(err)),
            ));
            return;
        };

        let result = jsval_to_webdriver(cx, global_scope, return_value.handle());
        let _ = self.senders.pipeline_to_constellation_sender.send((
            webview_id,
            pipeline_id,
            ScriptToConstellationMessage::FinishJavaScriptEvaluation(evaluation_id, result),
        ));
    }

    fn handle_refresh_cursor(&self, pipeline_id: PipelineId) {
        let Some(document) = self.documents.borrow().find_document(pipeline_id) else {
            return;
        };
        document.event_handler().handle_refresh_cursor();
    }

    pub(crate) fn is_servo_privileged(url: ServoUrl) -> bool {
        with_script_thread(|script_thread| script_thread.privileged_urls.contains(&url))
    }

    fn handle_request_screenshot_readiness(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        cx: &mut js::context::JSContext,
    ) {
        let Some(window) = self.documents.borrow().find_window(pipeline_id) else {
            let _ = self.senders.pipeline_to_constellation_sender.send((
                webview_id,
                pipeline_id,
                ScriptToConstellationMessage::RespondToScreenshotReadinessRequest(
                    ScreenshotReadinessResponse::NoLongerActive,
                ),
            ));
            return;
        };
        window.request_screenshot_readiness(cx);
    }

    fn handle_embedder_control_response(
        &self,
        id: EmbedderControlId,
        response: EmbedderControlResponse,
        cx: &mut js::context::JSContext,
    ) {
        let Some(document) = self.documents.borrow().find_document(id.pipeline_id) else {
            return;
        };
        document
            .embedder_controls()
            .handle_embedder_control_response(cx, id, response);
    }

    pub(crate) fn handle_update_pinch_zoom_infos(
        &self,
        cx: &mut JSContext,
        pipeline_id: PipelineId,
        pinch_zoom_infos: PinchZoomInfos,
    ) {
        let Some(window) = self.documents.borrow().find_window(pipeline_id) else {
            warn!("Visual viewport update for closed pipeline {pipeline_id}.");
            return;
        };

        window.maybe_update_visual_viewport(cx, pinch_zoom_infos);
    }

    pub(crate) fn devtools_want_updates_for_node(pipeline: PipelineId, node: &Node) -> bool {
        with_script_thread(|script_thread| {
            script_thread
                .devtools_state
                .wants_updates_for_node(pipeline, node)
        })
    }
}

impl Drop for ScriptThread {
    fn drop(&mut self) {
        SCRIPT_THREAD_ROOT.with(|root| {
            root.set(None);
        });
    }
}

fn dirty_document_before_unblocking_web_fonts(
    dirty_document: impl FnOnce(),
    unblock_web_fonts: impl FnOnce(),
) {
    dirty_document();
    unblock_web_fonts();
}

fn remaining_rendering_opportunity_delay(
    last_rendering_time: Option<DocumentTime>,
    now: DocumentTime,
    target_delay: Duration,
) -> Result<Duration, DocumentClockError> {
    let elapsed = match last_rendering_time {
        Some(last_rendering_time) => now.checked_duration_since(last_rendering_time)?,
        None => Duration::MAX,
    };
    Ok(target_delay - elapsed.min(target_delay))
}

fn renderer_may_drive_rendering(clock: &DocumentClock) -> bool {
    !clock.is_controlled()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use embedder_traits::{
        DocumentCaptureBlocker, DocumentCaptureConsumeRequest, DocumentCaptureDocumentEpoch,
        DocumentCapturePrecondition, DocumentCapturePreconditionId, DocumentCaptureQuietFence,
        DocumentCaptureSurfaceFingerprint, DocumentPaintPresentationTicket,
        DocumentPaintPresentationTicketId, DocumentProducerStability, DocumentSettlementSource,
        DocumentSettlementSourceDisposition, DocumentSettlementSourceEpoch,
        DocumentSettlementSourceIdentity, DocumentSettlementSourceSnapshot,
        DocumentTimeAdvanceToken, DocumentTimeControlCommand, DocumentTimeControlError,
        DocumentTimeControlRequestId, DocumentTimeControlTarget, DocumentTimeDocumentObservation,
        DocumentTimeProducerObservation, DocumentTrackedSourceKind,
        DocumentUnsupportedSourceReason, EventLoopWaker, ScriptToEmbedderChan,
        capture_blockers_internal, capture_producers_internal,
    };
    use euclid::{Box2D, Point2D, Size2D};
    use script_traits::{DiscardBrowsingContext, ScriptThreadMessage};
    use servo_base::Epoch;
    use servo_base::id::{Index, TEST_PIPELINE_ID, TEST_SCRIPT_EVENT_LOOP_ID, TEST_WEBVIEW_ID};
    use servo_geometry::DeviceIndependentPixel;
    use timers::{
        DocumentClock, DocumentClockConfiguration, DocumentClockError, DocumentExecutionLedger,
        DocumentExecutionLimits, DocumentProducerCheckpoint, DocumentProducerFence,
        DocumentProducerFenceError, DocumentProducerKind, DocumentProducerObservation,
        DocumentTime, DocumentUnixTime, TimerControlError, TimerEventRequest, TimerScheduler,
    };

    use super::{
        CONTROLLED_INPUT_BATCH_LIMIT, ControlledCaptureQuietState, ControlledCaptureRevision,
        ControlledDocumentProducerObserver, ControlledDocumentTimeRequest,
        ControlledDocumentTimeState, MixedMessage, ScriptThread,
        advance_document_producer_checkpoint_after_microtasks,
        begin_controlled_document_time_command, capture_revision_is_mechanically_qualified,
        command_requires_exact_target_before_action, controlled_advance_execution_guard,
        controlled_advance_is_qualified, controlled_document_time_now,
        controlled_event_consumes_ordinary_task_budget, controlled_producer_state_change_notifier,
        dirty_document_before_unblocking_web_fonts, drain_controlled_input_batch,
        enqueue_controlled_input, is_controlled_lifecycle_event,
        remaining_rendering_opportunity_delay, renderer_may_drive_rendering,
        take_controlled_lifecycle_event, take_controlled_turn, validate_capture_consume_request,
        validate_capture_layout_epoch, validate_conditional_advance_state,
        wake_controlled_owner_after_ordinary_input,
    };
    use crate::dom::document::controlled_unsupported_dom_sources;
    use crate::dom::globalscope::{
        ControlledGlobalSourceCounts, controlled_global_presence_sources,
    };
    use crate::messaging::{CommonScriptMsg, MainThreadScriptMsg};
    use crate::microtask::MicrotaskCheckpointResult;
    use crate::script_runtime::ScriptThreadEventCategory;
    use crate::task::TaskBox;
    use crate::task_source::TaskSourceName;

    struct NeverRunClassifierTask;

    #[derive(Clone)]
    struct CountingEventLoopWaker(Arc<AtomicUsize>);

    impl EventLoopWaker for CountingEventLoopWaker {
        fn clone_box(&self) -> Box<dyn EventLoopWaker> {
            Box::new(self.clone())
        }

        fn wake(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl TaskBox for NeverRunClassifierTask {
        fn name(&self) -> &'static str {
            "NeverRunClassifierTask"
        }

        fn run_box(self: Box<Self>, _: &mut js::context::JSContext) {
            panic!("classifier tests never execute tasks")
        }
    }

    fn control_target() -> DocumentTimeControlTarget {
        DocumentTimeControlTarget {
            webview_id: TEST_WEBVIEW_ID,
            event_loop_id: TEST_SCRIPT_EVENT_LOOP_ID,
            webview_epoch: Epoch::default(),
            pipelines: vec![TEST_PIPELINE_ID],
            fully_active_pipelines: vec![TEST_PIPELINE_ID],
        }
    }

    fn capture_surface() -> DocumentCaptureSurfaceFingerprint {
        DocumentCaptureSurfaceFingerprint::new(
            Size2D::<i32, DeviceIndependentPixel>::new(800, 600),
            Box2D::new(Point2D::new(0, 0), Point2D::new(800, 600)),
            1.0,
        )
        .unwrap()
    }

    fn settled_collector_sources() -> Vec<DocumentSettlementSource> {
        let mut sources = controlled_global_presence_sources(
            TEST_PIPELINE_ID,
            ControlledGlobalSourceCounts::default(),
        );
        sources.push(DocumentSettlementSource::tracked_presence_internal(
            TEST_PIPELINE_ID,
            DocumentTrackedSourceKind::WebSocket,
            0,
        ));
        sources.push(DocumentSettlementSource::tracked_presence_internal(
            TEST_PIPELINE_ID,
            DocumentTrackedSourceKind::Worklet,
            0,
        ));
        sources
    }

    fn capture_revision(
        clock: &DocumentClock,
        fence: &DocumentProducerFence,
        input_revision: u64,
        sources: Vec<DocumentSettlementSource>,
    ) -> ControlledCaptureRevision {
        ControlledCaptureRevision {
            target: control_target(),
            clock_id: clock.id(),
            now: clock.now(),
            input_revision,
            pending_events: 0,
            input_batch_saturated: false,
            producer_fence_id: fence.id(),
            producer_snapshot: fence.snapshot(),
            documents: vec![DocumentTimeDocumentObservation {
                pipeline_id: TEST_PIPELINE_ID,
                script_rendering_epoch: Some(Epoch::default()),
                readiness_blockers: Vec::new(),
            }],
            execution: clock.execution_ledger().map(|ledger| ledger.observation()),
            next_deadline: None,
            sources,
        }
    }

    fn controlled_capture_clock() -> DocumentClock {
        DocumentClock::new(DocumentClockConfiguration::Controlled {
            initial_time_ns: 0,
            unix_time_origin_ns: DocumentUnixTime::default(),
            execution_limits: Some(DocumentExecutionLimits::API2_V1_DEFAULT),
        })
    }

    fn issue_test_capture_precondition(
        state: &mut ControlledDocumentTimeState,
        clock: &DocumentClock,
        fence: &DocumentProducerFence,
        sources: DocumentSettlementSourceSnapshot,
    ) -> DocumentCapturePrecondition {
        let checkpoint = DocumentProducerCheckpoint::ZERO
            .checked_next()
            .unwrap()
            .checked_next()
            .unwrap();
        state
            .issue_capture_precondition(
                &control_target(),
                clock,
                clock.now(),
                state.input_revision().unwrap(),
                0,
                false,
                DocumentTimeProducerObservation {
                    fence_id: fence.id(),
                    checkpoint,
                    snapshot: fence.snapshot(),
                    stability: DocumentProducerStability::StableEmpty,
                },
                clock.execution_ledger().unwrap().observation(),
                None,
                sources,
                vec![DocumentCaptureDocumentEpoch {
                    pipeline_id: TEST_PIPELINE_ID,
                    script_rendering_epoch: Epoch::default(),
                    readiness_blockers: Vec::new(),
                }],
                capture_surface(),
            )
            .unwrap()
    }

    fn test_presentation_ticket(
        precondition: &DocumentCapturePrecondition,
    ) -> DocumentPaintPresentationTicket {
        let document = precondition
            .documents()
            .first()
            .expect("test capture precondition has one document");
        DocumentPaintPresentationTicket::new_internal(
            DocumentPaintPresentationTicketId::new(23),
            precondition.id(),
            precondition.target().clone(),
            document.pipeline_id,
            document.script_rendering_epoch,
            precondition.surface(),
            29,
            31,
        )
    }

    struct GuardedAdvanceFixture {
        state: ControlledDocumentTimeState,
        token: DocumentTimeAdvanceToken,
        clock: DocumentClock,
        execution_ledger: DocumentExecutionLedger,
        fence: DocumentProducerFence,
        checkpoint: DocumentProducerCheckpoint,
        scheduler: TimerScheduler,
        callbacks: Arc<AtomicUsize>,
    }

    impl GuardedAdvanceFixture {
        fn new() -> Self {
            Self::with_virtual_span(None)
        }

        fn with_virtual_span(virtual_span: Option<DocumentTime>) -> Self {
            let clock = DocumentClock::new(DocumentClockConfiguration::Controlled {
                initial_time_ns: 0,
                unix_time_origin_ns: timers::DocumentUnixTime::default(),
                execution_limits: Some(DocumentExecutionLimits {
                    ordinary_tasks: 0,
                    microtasks: 1,
                    rendering_opportunities: 1,
                    mutations: 1,
                    virtual_span,
                }),
            });
            let execution_ledger = clock
                .execution_ledger()
                .expect("fixture installs controlled execution limits");
            let fence =
                DocumentProducerFence::with_execution_ledger(Some(execution_ledger.clone()));
            let checkpoint = DocumentProducerCheckpoint::ZERO
                .checked_next()
                .unwrap()
                .checked_next()
                .unwrap();
            let callbacks = Arc::new(AtomicUsize::new(0));
            let callback_count = callbacks.clone();
            let mut scheduler = TimerScheduler::with_clock(clock.clone());
            scheduler.schedule_timer(TimerEventRequest {
                callback: Box::new(move || {
                    callback_count.fetch_add(1, Ordering::SeqCst);
                }),
                duration: Duration::from_nanos(10),
            });
            let producers = DocumentTimeProducerObservation {
                fence_id: fence.id(),
                checkpoint,
                snapshot: fence.snapshot(),
                stability: DocumentProducerStability::StableEmpty,
            };
            let mut state = ControlledDocumentTimeState::default();
            let token = state
                .issue_advance_token(
                    &control_target(),
                    &clock,
                    clock.now(),
                    scheduler.finite_deadline_snapshot().unwrap().unwrap(),
                    0,
                    false,
                    producers,
                )
                .unwrap();
            Self {
                state,
                token,
                clock,
                execution_ledger,
                fence,
                checkpoint,
                scheduler,
                callbacks,
            }
        }

        fn attempt(
            &mut self,
            token: &DocumentTimeAdvanceToken,
            target: &DocumentTimeControlTarget,
            pending_events: u64,
            input_batch_saturated: bool,
        ) -> Result<(), DocumentTimeControlError> {
            self.state.consume_advance_token(token)?;
            let input_revision = self.state.input_revision()?;
            let expected_producers = token.producers();
            let guarded = self
                .fence
                .with_matching_snapshot(expected_producers.snapshot, || {
                    validate_conditional_advance_state(
                        token,
                        target,
                        &self.clock,
                        input_revision,
                        pending_events,
                        input_batch_saturated,
                        &self.fence,
                        self.checkpoint,
                        expected_producers.snapshot,
                    )?;
                    self.scheduler
                        .validate_deadline_snapshot(token.deadline())
                        .map_err(DocumentTimeControlError::Timer)?;
                    let _execution_guard = controlled_advance_execution_guard(
                        Some(&self.execution_ledger),
                        token.deadline().deadline,
                    )?;
                    self.scheduler
                        .validate_and_advance_from(token.now(), token.deadline())
                        .map_err(DocumentTimeControlError::Timer)
                });
            match guarded {
                Ok(result) => result,
                Err(mismatch) => Err(DocumentTimeControlError::AdvanceProducerChanged {
                    expected: Box::new(expected_producers),
                    observed: Box::new(DocumentTimeProducerObservation {
                        fence_id: self.fence.id(),
                        checkpoint: self.checkpoint,
                        snapshot: mismatch.observed(),
                        stability: DocumentProducerStability::UnchangedCheckpoint,
                    }),
                }),
            }
        }

        fn assert_unchanged(&self) {
            assert_eq!(self.clock.now(), DocumentTime::ZERO);
            assert_eq!(
                self.scheduler.finite_deadline_snapshot().unwrap(),
                Some(self.token.deadline())
            );
            assert_eq!(self.callbacks.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn controlled_queue_keeps_commands_out_of_exact_one_turn_order() {
        let mut events = VecDeque::new();
        let mut requests: VecDeque<ControlledDocumentTimeRequest> = VecDeque::new();
        enqueue_controlled_input(&mut events, &mut requests, MixedMessage::TimerFired);
        enqueue_controlled_input(
            &mut events,
            &mut requests,
            MixedMessage::FromConstellation(ScriptThreadMessage::ControlDocumentTime(
                DocumentTimeControlRequestId::new(7),
                control_target(),
                DocumentTimeControlCommand::DriveOneTurn,
            )),
        );
        enqueue_controlled_input(&mut events, &mut requests, MixedMessage::TimerFired);

        assert_eq!(events.len(), 2);
        assert_eq!(requests.len(), 1);
        assert!(matches!(events.pop_front(), Some(MixedMessage::TimerFired)));
        assert_eq!(events.len(), 1, "one drive leaves the next event queued");
        let request = requests.pop_front().unwrap();
        assert_eq!(request.request_id.get(), 7);
        assert_eq!(request.command, DocumentTimeControlCommand::DriveOneTurn);
    }

    #[test]
    fn ordinary_controlled_input_wakes_after_an_older_producer_signal() {
        let (embedder_sender, embedder_receiver) = crossbeam_channel::unbounded();
        let wake_count = Arc::new(AtomicUsize::new(0));
        let sender = ScriptToEmbedderChan::new(
            embedder_sender,
            Box::new(CountingEventLoopWaker(wake_count.clone())),
        );

        sender.wake().unwrap();
        let producer_wake = wake_count.load(Ordering::SeqCst);
        let mut events = VecDeque::new();
        let mut requests = VecDeque::new();
        let ordinary =
            enqueue_controlled_input(&mut events, &mut requests, MixedMessage::TimerFired);
        wake_controlled_owner_after_ordinary_input(&sender, u64::from(ordinary));

        assert_eq!(events.len(), 1);
        assert!(requests.is_empty());
        assert!(wake_count.load(Ordering::SeqCst) > producer_wake);
        assert!(matches!(
            embedder_receiver.try_recv(),
            Err(crossbeam_channel::TryRecvError::Empty)
        ));

        let after_ordinary = wake_count.load(Ordering::SeqCst);
        wake_controlled_owner_after_ordinary_input(&sender, 0);
        assert_eq!(wake_count.load(Ordering::SeqCst), after_ordinary);
    }

    #[test]
    fn controlled_producer_wakes_do_not_require_an_execution_ledger() {
        let (embedder_sender, _embedder_receiver) = crossbeam_channel::unbounded();
        let wake_count = Arc::new(AtomicUsize::new(0));
        let sender = ScriptToEmbedderChan::new(
            embedder_sender,
            Box::new(CountingEventLoopWaker(wake_count.clone())),
        );
        let controlled_clock = DocumentClock::new(DocumentClockConfiguration::Controlled {
            initial_time_ns: 0,
            unix_time_origin_ns: DocumentUnixTime::default(),
            execution_limits: None,
        });
        assert!(controlled_clock.execution_ledger().is_none());
        let fence = DocumentProducerFence::with_execution_ledger_and_notifier(
            None,
            controlled_producer_state_change_notifier(&controlled_clock, &sender),
        );

        let producer = fence.begin(DocumentProducerKind::Resource).unwrap();
        assert_eq!(wake_count.load(Ordering::SeqCst), 1);
        drop(producer);
        assert_eq!(wake_count.load(Ordering::SeqCst), 2);

        let realtime_clock = DocumentClock::new(DocumentClockConfiguration::Realtime);
        assert!(controlled_producer_state_change_notifier(&realtime_clock, &sender).is_none());
    }

    #[test]
    fn controlled_shutdown_cannot_be_stranded_behind_buffered_work() {
        let mut events = VecDeque::new();
        let mut requests = VecDeque::new();
        let mut input = [
            MixedMessage::TimerFired,
            MixedMessage::FromConstellation(ScriptThreadMessage::ExitPipeline(
                TEST_WEBVIEW_ID,
                TEST_PIPELINE_ID,
                DiscardBrowsingContext::Yes,
            )),
            MixedMessage::TimerFired,
            MixedMessage::FromConstellation(ScriptThreadMessage::ExitScriptThread),
        ]
        .into_iter();

        let batch = drain_controlled_input_batch(&mut events, &mut requests, &mut input);
        assert!(!batch.saturated);
        assert_eq!(batch.ordinary_events, 4);
        assert!(requests.is_empty());

        assert!(matches!(
            take_controlled_lifecycle_event(&mut events),
            Some(MixedMessage::FromConstellation(
                ScriptThreadMessage::ExitPipeline(..)
            ))
        ));
        assert!(matches!(
            take_controlled_lifecycle_event(&mut events),
            Some(MixedMessage::FromConstellation(
                ScriptThreadMessage::ExitScriptThread
            ))
        ));
        assert_eq!(events.len(), 2);
        assert!(take_controlled_lifecycle_event(&mut events).is_none());
        assert!(
            events
                .iter()
                .all(|event| matches!(event, MixedMessage::TimerFired))
        );

        assert!(is_controlled_lifecycle_event(
            &MixedMessage::FromConstellation(ScriptThreadMessage::ExitPipeline(
                TEST_WEBVIEW_ID,
                TEST_PIPELINE_ID,
                DiscardBrowsingContext::Yes,
            ))
        ));
        assert!(is_controlled_lifecycle_event(
            &MixedMessage::FromConstellation(ScriptThreadMessage::ExitScriptThread)
        ));
        assert!(!is_controlled_lifecycle_event(&MixedMessage::TimerFired));
    }

    #[test]
    fn empty_controlled_queue_uses_one_existing_noop_checkpoint_turn() {
        let mut events = VecDeque::new();

        let (event, is_checkpoint_turn) = take_controlled_turn(&mut events);

        assert!(is_checkpoint_turn);
        assert!(matches!(
            event,
            MixedMessage::FromScript(MainThreadScriptMsg::WakeUp)
        ));
        assert!(events.is_empty());
    }

    #[test]
    fn controlled_turn_never_skips_a_queued_page_event_for_a_checkpoint_turn() {
        let mut events = VecDeque::from([MixedMessage::TimerFired]);

        let (event, is_checkpoint_turn) = take_controlled_turn(&mut events);

        assert!(!is_checkpoint_turn);
        assert!(matches!(event, MixedMessage::TimerFired));
        assert!(events.is_empty());
    }

    #[test]
    fn controlled_task_classifier_excludes_only_pump_markers() {
        let pump_markers = [
            MixedMessage::TimerFired,
            MixedMessage::FromScript(MainThreadScriptMsg::Inactive),
            MixedMessage::FromScript(MainThreadScriptMsg::WakeUp),
            MixedMessage::FromConstellation(ScriptThreadMessage::TickAllAnimations(vec![])),
        ];
        assert!(
            pump_markers
                .iter()
                .all(|event| !controlled_event_consumes_ordinary_task_budget(event))
        );

        let real_task =
            MixedMessage::FromScript(MainThreadScriptMsg::Common(CommonScriptMsg::Task(
                ScriptThreadEventCategory::TimerEvent,
                Box::new(NeverRunClassifierTask),
                Some(TEST_PIPELINE_ID),
                TaskSourceName::Timer,
            )));
        assert!(controlled_event_consumes_ordinary_task_budget(&real_task));
    }

    #[test]
    fn only_a_completed_microtask_checkpoint_mints_a_producer_checkpoint() {
        let checkpoint = Cell::new(DocumentProducerCheckpoint::ZERO);

        advance_document_producer_checkpoint_after_microtasks(
            &checkpoint,
            MicrotaskCheckpointResult::AlreadyPerforming,
        );
        assert_eq!(checkpoint.get(), DocumentProducerCheckpoint::ZERO);

        advance_document_producer_checkpoint_after_microtasks(
            &checkpoint,
            MicrotaskCheckpointResult::ExecutionTerminated,
        );
        assert_eq!(checkpoint.get(), DocumentProducerCheckpoint::ZERO);

        advance_document_producer_checkpoint_after_microtasks(
            &checkpoint,
            MicrotaskCheckpointResult::Completed,
        );
        assert_eq!(
            checkpoint.get(),
            DocumentProducerCheckpoint::ZERO.checked_next().unwrap()
        );
    }

    #[test]
    fn controlled_input_batch_is_bounded_under_a_continuously_ready_source() {
        let mut events = VecDeque::new();
        let mut requests = VecDeque::new();
        let mut input = (0..CONTROLLED_INPUT_BATCH_LIMIT + 1).map(|_| MixedMessage::TimerFired);

        let saturated = drain_controlled_input_batch(&mut events, &mut requests, &mut input);

        assert!(saturated.saturated);
        assert_eq!(
            saturated.ordinary_events,
            CONTROLLED_INPUT_BATCH_LIMIT as u64
        );
        assert_eq!(events.len(), CONTROLLED_INPUT_BATCH_LIMIT);
        assert!(requests.is_empty());
        assert!(
            input.next().is_some(),
            "bounded intake leaves later work queued"
        );
    }

    #[test]
    fn queued_task_invalidates_conditional_advance_without_moving_time() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();
        fixture.state.record_ordinary_inputs(1);

        assert!(matches!(
            fixture.attempt(&token, &control_target(), 1, false),
            Err(DocumentTimeControlError::AdvanceInputChanged {
                expected_revision: 0,
                observed_revision: 1,
                pending_events: 1,
                input_batch_saturated: false,
            })
        ));
        fixture.assert_unchanged();
    }

    #[test]
    fn terminal_execution_rejects_guarded_advance_before_clock_mutation() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();
        let terminal = fixture
            .execution_ledger
            .begin_ordinary_task()
            .expect_err("zero task budget must latch terminal state");

        assert_eq!(
            fixture.attempt(&token, &control_target(), 0, false),
            Err(DocumentTimeControlError::ExecutionTerminated(terminal))
        );
        fixture.assert_unchanged();
    }

    #[test]
    fn clock_terminal_freezes_time_and_observe_sampling_surfaces_exact_error() {
        const ADVERSARIAL_EPOCH_NS: i128 = 8_639_999_999_999_979_000_000;
        let clock = DocumentClock::new(DocumentClockConfiguration::Controlled {
            initial_time_ns: 0,
            unix_time_origin_ns: timers::DocumentUnixTime::from_nanos(ADVERSARIAL_EPOCH_NS),
            execution_limits: None,
        });
        let error = clock
            .javascript_date_time_microseconds()
            .expect_err("adversarial Date millisecond must latch a terminal");

        assert_eq!(clock.try_now(), Ok(DocumentTime::ZERO));
        assert_eq!(clock.now(), DocumentTime::ZERO);
        assert_eq!(clock.advance_to(DocumentTime::from_nanos(1)), Err(error));
        assert_eq!(
            controlled_document_time_now(&clock),
            Err(DocumentTimeControlError::Clock(error))
        );
    }

    #[test]
    fn saturated_final_intake_invalidates_conditional_advance() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();

        assert!(matches!(
            fixture.attempt(&token, &control_target(), 0, true),
            Err(DocumentTimeControlError::AdvanceInputChanged {
                input_batch_saturated: true,
                ..
            })
        ));
        fixture.assert_unchanged();
    }

    #[test]
    fn live_resource_lease_invalidates_conditional_advance() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();
        let resource = fixture.fence.begin(DocumentProducerKind::Resource).unwrap();

        assert!(matches!(
            fixture.attempt(&token, &control_target(), 0, false),
            Err(DocumentTimeControlError::AdvanceProducerChanged { observed, .. })
                if observed.snapshot.pending() == 1
        ));
        fixture.assert_unchanged();
        drop(resource);
    }

    #[test]
    fn pipeline_target_switch_invalidates_conditional_advance() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();
        let mut changed_target = control_target();
        changed_target.fully_active_pipelines.clear();

        assert!(matches!(
            fixture.attempt(&token, &changed_target, 0, false),
            Err(DocumentTimeControlError::TargetChanged { .. })
        ));
        fixture.assert_unchanged();
    }

    #[test]
    fn checkpoint_generation_drift_invalidates_conditional_advance() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();
        fixture.checkpoint = fixture.checkpoint.checked_next().unwrap();

        assert!(matches!(
            fixture.attempt(&token, &control_target(), 0, false),
            Err(DocumentTimeControlError::AdvanceProducerChanged { expected, observed })
                if expected.checkpoint != observed.checkpoint
        ));
        fixture.assert_unchanged();
    }

    #[test]
    fn clock_drift_invalidates_conditional_advance_without_reaching_deadline() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();
        fixture
            .clock
            .advance_to(DocumentTime::from_nanos(1))
            .unwrap();

        assert!(matches!(
            fixture.attempt(&token, &control_target(), 0, false),
            Err(DocumentTimeControlError::AdvanceClockChanged {
                expected_now: DocumentTime::ZERO,
                observed_now,
                ..
            }) if observed_now == DocumentTime::from_nanos(1)
        ));
        assert_eq!(fixture.clock.now(), DocumentTime::from_nanos(1));
        assert_eq!(
            fixture.scheduler.finite_deadline_snapshot().unwrap(),
            Some(token.deadline())
        );
    }

    #[test]
    fn cancelled_deadline_invalidates_conditional_advance_before_clock_mutation() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();
        fixture.scheduler.cancel_timer(token.deadline().id);

        assert!(matches!(
            fixture.attempt(&token, &control_target(), 0, false),
            Err(DocumentTimeControlError::Timer(
                TimerControlError::StaleDeadline { observed: None, .. }
            ))
        ));
        assert_eq!(fixture.clock.now(), DocumentTime::ZERO);
        assert_eq!(fixture.callbacks.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stale_over_span_deadline_does_not_latch_execution_terminal() {
        let mut fixture =
            GuardedAdvanceFixture::with_virtual_span(Some(DocumentTime::from_nanos(5)));
        let token = fixture.token.clone();
        fixture.scheduler.cancel_timer(token.deadline().id);

        assert!(matches!(
            fixture.attempt(&token, &control_target(), 0, false),
            Err(DocumentTimeControlError::Timer(
                TimerControlError::StaleDeadline { observed: None, .. }
            ))
        ));
        assert_eq!(fixture.execution_ledger.observation().terminal, None);
        assert_eq!(fixture.clock.now(), DocumentTime::ZERO);
        assert_eq!(fixture.callbacks.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn replacement_deadline_invalidates_token_without_moving_time() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();
        fixture.scheduler.cancel_timer(token.deadline().id);
        fixture.scheduler.schedule_timer(TimerEventRequest {
            callback: Box::new(|| {}),
            duration: Duration::from_nanos(5),
        });

        assert!(matches!(
            fixture.attempt(&token, &control_target(), 0, false),
            Err(DocumentTimeControlError::Timer(
                TimerControlError::StaleDeadline {
                    observed: Some(observed),
                    ..
                }
            )) if observed.deadline == DocumentTime::from_nanos(5)
        ));
        assert_eq!(fixture.clock.now(), DocumentTime::ZERO);
    }

    #[test]
    fn superseded_and_consumed_advance_tokens_are_single_use() {
        let mut fixture = GuardedAdvanceFixture::new();
        let first = fixture.token.clone();
        let second = fixture
            .state
            .issue_advance_token(
                &control_target(),
                &fixture.clock,
                fixture.clock.now(),
                fixture
                    .scheduler
                    .finite_deadline_snapshot()
                    .unwrap()
                    .unwrap(),
                0,
                false,
                first.producers(),
            )
            .unwrap();

        assert!(matches!(
            fixture.state.consume_advance_token(&first),
            Err(DocumentTimeControlError::StaleAdvanceToken { expected, observed })
                if expected == second.id() && observed == first.id()
        ));
        assert!(matches!(
            fixture.state.consume_advance_token(&second),
            Err(DocumentTimeControlError::AdvanceTokenUnavailable { observed })
                if observed == second.id()
        ));

        let mut successful = GuardedAdvanceFixture::new();
        let token = successful.token.clone();
        successful
            .attempt(&token, &control_target(), 0, false)
            .unwrap();
        assert!(matches!(
            successful.state.consume_advance_token(&token),
            Err(DocumentTimeControlError::AdvanceTokenUnavailable { .. })
        ));
    }

    #[test]
    fn prepare_reemits_only_an_exact_prior_finite_advance_token() {
        let mut fixture = GuardedAdvanceFixture::new();
        begin_controlled_document_time_command(
            &mut fixture.state,
            &DocumentTimeControlCommand::PrepareCapture(capture_surface()),
        );
        let observed_producers = DocumentTimeProducerObservation {
            fence_id: fixture.fence.id(),
            checkpoint: fixture.checkpoint,
            snapshot: fixture.fence.snapshot(),
            stability: DocumentProducerStability::UnchangedCheckpoint,
        };
        let prior = fixture.state.issued_advance_token.take();
        let retained = fixture
            .state
            .restore_advance_token_for_preparation(
                prior,
                &control_target(),
                &fixture.clock,
                fixture.clock.now(),
                Some(fixture.token.deadline()),
                fixture.token.input_revision(),
                0,
                false,
                observed_producers,
            )
            .expect("unchanged preparation must retain the prior finite authority");
        assert_eq!(retained, fixture.token);
        fixture.state.consume_advance_token(&retained).unwrap();

        let mut changed = GuardedAdvanceFixture::new();
        begin_controlled_document_time_command(
            &mut changed.state,
            &DocumentTimeControlCommand::PrepareCapture(capture_surface()),
        );
        let prior = changed.state.issued_advance_token.take();
        assert!(
            changed
                .state
                .restore_advance_token_for_preparation(
                    prior,
                    &control_target(),
                    &changed.clock,
                    changed.clock.now(),
                    Some(changed.token.deadline()),
                    changed.token.input_revision(),
                    1,
                    false,
                    DocumentTimeProducerObservation {
                        fence_id: changed.fence.id(),
                        checkpoint: changed.checkpoint,
                        snapshot: changed.fence.snapshot(),
                        stability: DocumentProducerStability::UnchangedCheckpoint,
                    },
                )
                .is_none()
        );
        assert!(matches!(
            changed.state.consume_advance_token(&changed.token),
            Err(DocumentTimeControlError::AdvanceTokenUnavailable { .. })
        ));
    }

    #[test]
    fn two_fresh_drive_checkpoints_then_same_checkpoint_prepare_issues_capture() {
        let clock = controlled_capture_clock();
        let fence = DocumentProducerFence::with_execution_ledger(clock.execution_ledger());
        let revision = capture_revision(&clock, &fence, 0, settled_collector_sources());
        assert!(capture_revision_is_mechanically_qualified(&revision));
        let checkpoint_1 = DocumentProducerCheckpoint::ZERO.checked_next().unwrap();
        let checkpoint_2 = checkpoint_1.checked_next().unwrap();
        let mut quiet = ControlledCaptureQuietState::default();

        let (first_sources, first_qualified) =
            quiet.observe(checkpoint_1, revision.clone(), true).unwrap();
        assert!(!first_qualified);
        let (second_sources, second_qualified) =
            quiet.observe(checkpoint_2, revision.clone(), true).unwrap();
        assert!(second_qualified);
        assert_eq!(first_sources.source_epoch(), second_sources.source_epoch());

        // PrepareCapture performs no microtask checkpoint. Re-observing checkpoint two must
        // preserve, but cannot create, the qualification established by the two drives.
        let (prepare_sources, prepare_qualified) =
            quiet.observe(checkpoint_2, revision.clone(), true).unwrap();
        assert!(prepare_qualified);
        let observed_producers = DocumentTimeProducerObservation {
            fence_id: fence.id(),
            checkpoint: checkpoint_2,
            snapshot: fence.snapshot(),
            stability: DocumentProducerStability::UnchangedCheckpoint,
        };
        let capture_producers = capture_producers_internal(observed_producers, prepare_qualified);
        assert_eq!(
            capture_producers.stability,
            DocumentProducerStability::StableEmpty
        );
        assert!(!controlled_advance_is_qualified(
            false,
            0,
            false,
            observed_producers,
        ));
        assert!(controlled_advance_is_qualified(
            false,
            0,
            false,
            capture_producers,
        ));
        let blockers = capture_blockers_internal(
            &revision.target,
            &capture_surface(),
            0,
            false,
            capture_producers,
            &revision.documents,
            revision.execution,
            false,
            &prepare_sources,
            prepare_qualified,
        );
        assert!(blockers.is_empty());

        let mut state = ControlledDocumentTimeState::default();
        let precondition =
            issue_test_capture_precondition(&mut state, &clock, &fence, prepare_sources);
        assert_eq!(state.consume_capture_precondition(&precondition), Ok(()));
    }

    #[test]
    fn source_epoch_change_requires_two_new_fresh_drive_checkpoints() {
        let clock = controlled_capture_clock();
        let fence = DocumentProducerFence::with_execution_ledger(clock.execution_ledger());
        let checkpoint_1 = DocumentProducerCheckpoint::ZERO.checked_next().unwrap();
        let checkpoint_2 = checkpoint_1.checked_next().unwrap();
        let checkpoint_3 = checkpoint_2.checked_next().unwrap();
        let checkpoint_4 = checkpoint_3.checked_next().unwrap();
        let mut quiet = ControlledCaptureQuietState::default();
        let initial = capture_revision(&clock, &fence, 0, settled_collector_sources());

        assert!(
            !quiet
                .observe(checkpoint_1, initial.clone(), true)
                .unwrap()
                .1
        );
        let (initial_snapshot, qualified) = quiet.observe(checkpoint_2, initial, true).unwrap();
        assert!(qualified);

        let mut changed_sources = settled_collector_sources();
        changed_sources.push(DocumentSettlementSource::animation_frame_internal(
            TEST_PIPELINE_ID,
            17,
            false,
        ));
        let changed = capture_revision(&clock, &fence, 0, changed_sources);
        let (changed_snapshot, changed_qualified) =
            quiet.observe(checkpoint_3, changed.clone(), true).unwrap();
        assert!(!changed_qualified, "changed checkpoint is candidate one");
        assert_eq!(
            changed_snapshot.source_epoch().get(),
            initial_snapshot.source_epoch().get() + 1
        );
        assert!(
            !quiet
                .observe(checkpoint_3, changed.clone(), true)
                .unwrap()
                .1,
            "same-checkpoint Observe/Prepare cannot strengthen candidate one"
        );
        assert!(quiet.observe(checkpoint_4, changed, true).unwrap().1);
    }

    #[test]
    fn source_epoch_overflow_is_sticky_and_clears_the_previously_qualified_revision() {
        let clock = controlled_capture_clock();
        let fence = DocumentProducerFence::with_execution_ledger(clock.execution_ledger());
        let checkpoint_1 = DocumentProducerCheckpoint::ZERO.checked_next().unwrap();
        let checkpoint_2 = checkpoint_1.checked_next().unwrap();
        let checkpoint_3 = checkpoint_2.checked_next().unwrap();
        let checkpoint_4 = checkpoint_3.checked_next().unwrap();
        let initial = capture_revision(&clock, &fence, 0, settled_collector_sources());
        let mut quiet = ControlledCaptureQuietState {
            source_epoch: u64::MAX,
            source_epoch_initialized: true,
            source_epoch_overflowed: false,
            last_sources: Some(initial.sources.clone()),
            quiet_fence: DocumentCaptureQuietFence::default(),
        };

        let first = quiet.observe(checkpoint_1, initial.clone(), true).unwrap();
        assert_eq!(first.0.source_epoch().get(), u64::MAX);
        assert!(!first.1);
        assert!(
            quiet
                .observe(checkpoint_2, initial.clone(), true)
                .unwrap()
                .1
        );

        let mut changed_sources = initial.sources.clone();
        changed_sources.push(DocumentSettlementSource::animation_frame_internal(
            TEST_PIPELINE_ID,
            19,
            false,
        ));
        let changed = capture_revision(&clock, &fence, 0, changed_sources);
        assert_eq!(
            quiet.observe(checkpoint_3, changed.clone(), true),
            Err(DocumentTimeControlError::CaptureSourceEpochOverflow)
        );
        assert!(quiet.source_epoch_overflowed);
        assert_eq!(quiet.source_epoch, u64::MAX);
        assert_eq!(quiet.last_sources.as_ref(), Some(&initial.sources));

        // An intervening Observe/Prepare attempt cannot clear the terminal epoch state, and
        // returning to the formerly qualified source vector cannot resurrect its quiet revision.
        assert_eq!(
            quiet.observe(checkpoint_3, changed, true),
            Err(DocumentTimeControlError::CaptureSourceEpochOverflow)
        );
        assert_eq!(
            quiet.observe(checkpoint_4, initial.clone(), true),
            Err(DocumentTimeControlError::CaptureSourceEpochOverflow)
        );

        // Test-only fault injection proves the failed R -> R2 transition invalidated the fence
        // before the checked increment: even if the terminal latch were cleared incorrectly, R
        // would have to start qualification again rather than reusing its former stable state.
        quiet.source_epoch_overflowed = false;
        assert!(
            !quiet.observe(checkpoint_4, initial, true).unwrap().1,
            "overflow invalidated the formerly stable quiet revision"
        );
    }

    #[test]
    fn actual_collector_entries_cover_detached_dom_and_live_external_sources() {
        // The DOM helper consumes owner-tracker facts, not connected-tree traversal facts. These
        // identities therefore model live detached media/canvas nodes exactly as production does.
        let mut sources = controlled_global_presence_sources(
            TEST_PIPELINE_ID,
            ControlledGlobalSourceCounts {
                event_sources: 1,
                broadcast_channels: 1,
                message_ports: 1,
                media_session_action_handlers: 1,
                dedicated_workers: 1,
                indexed_db_factories: 1,
                gpu_devices: 1,
                storage_event_listeners: 1,
                cookie_store_pending: 1,
                service_worker_pending: 1,
                service_worker_messaging: 1,
                web_xr: 1,
                storage_manager: 1,
                bluetooth: 1,
                rtc_peer_connection: 1,
                media_stream: 1,
                web_audio: 1,
                notification: 1,
                web_gpu_api: 1,
                offscreen_canvas: 1,
            },
        );
        sources.push(DocumentSettlementSource::tracked_presence_internal(
            TEST_PIPELINE_ID,
            DocumentTrackedSourceKind::WebSocket,
            1,
        ));
        sources.push(DocumentSettlementSource::tracked_presence_internal(
            TEST_PIPELINE_ID,
            DocumentTrackedSourceKind::EmbedderControl,
            1,
        ));
        sources.push(DocumentSettlementSource::tracked_presence_internal(
            TEST_PIPELINE_ID,
            DocumentTrackedSourceKind::Worklet,
            1,
        ));
        sources.extend(controlled_unsupported_dom_sources(
            TEST_PIPELINE_ID,
            [
                (41, DocumentUnsupportedSourceReason::MediaElement),
                (42, DocumentUnsupportedSourceReason::Canvas2d),
                (42, DocumentUnsupportedSourceReason::Canvas2d),
            ],
        ));
        let snapshot = DocumentSettlementSourceSnapshot::new_internal(
            DocumentSettlementSourceEpoch::new(7),
            sources,
        );

        let tracked_kinds = snapshot
            .sources()
            .iter()
            .filter_map(|source| match source.identity() {
                DocumentSettlementSourceIdentity::TrackedPresence { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            tracked_kinds,
            vec![
                DocumentTrackedSourceKind::WebSocket,
                DocumentTrackedSourceKind::EventSource,
                DocumentTrackedSourceKind::BroadcastChannel,
                DocumentTrackedSourceKind::MessagePort,
                DocumentTrackedSourceKind::EmbedderControl,
                DocumentTrackedSourceKind::MediaSessionActionHandler,
                DocumentTrackedSourceKind::DedicatedWorker,
                DocumentTrackedSourceKind::Worklet,
                DocumentTrackedSourceKind::IndexedDb,
                DocumentTrackedSourceKind::GpuDevice,
                DocumentTrackedSourceKind::StorageEventListener,
                DocumentTrackedSourceKind::CookieStorePending,
                DocumentTrackedSourceKind::ServiceWorkerPending,
                DocumentTrackedSourceKind::ServiceWorkerMessaging,
                DocumentTrackedSourceKind::WebXr,
                DocumentTrackedSourceKind::StorageManager,
                DocumentTrackedSourceKind::Bluetooth,
                DocumentTrackedSourceKind::RtcPeerConnection,
                DocumentTrackedSourceKind::MediaStream,
                DocumentTrackedSourceKind::WebAudio,
                DocumentTrackedSourceKind::Notification,
                DocumentTrackedSourceKind::WebGpuApi,
                DocumentTrackedSourceKind::OffscreenCanvas,
            ]
        );

        assert_eq!(
            snapshot.sources().len(),
            25,
            "duplicate node ids are canonicalized"
        );
        assert_eq!(
            snapshot
                .sources()
                .iter()
                .filter(|source| matches!(
                    source.disposition(),
                    DocumentSettlementSourceDisposition::OpenEnded(_)
                ))
                .count(),
            7
        );
        assert_eq!(
            snapshot
                .sources()
                .iter()
                .filter(|source| matches!(
                    source.disposition(),
                    DocumentSettlementSourceDisposition::Unsupported(_)
                ))
                .count(),
            18
        );

        let clock = controlled_capture_clock();
        let fence = DocumentProducerFence::with_execution_ledger(clock.execution_ledger());
        let revision = capture_revision(&clock, &fence, 0, snapshot.sources().to_vec());
        let producers = DocumentTimeProducerObservation {
            fence_id: fence.id(),
            checkpoint: DocumentProducerCheckpoint::ZERO.checked_next().unwrap(),
            snapshot: fence.snapshot(),
            stability: DocumentProducerStability::StableEmpty,
        };
        let blockers = capture_blockers_internal(
            &revision.target,
            &capture_surface(),
            0,
            false,
            producers,
            &revision.documents,
            revision.execution,
            false,
            &snapshot,
            true,
        );
        assert!(blockers.contains(&DocumentCaptureBlocker::OpenEndedSource));
        assert!(blockers.contains(&DocumentCaptureBlocker::UnsupportedSource));
    }

    #[test]
    fn dom_timer_source_overflow_maps_to_the_control_protocol_clock_error() {
        assert_eq!(
            ScriptThread::map_controlled_settlement_sources(Err(DocumentClockError::Overflow)),
            Err(DocumentTimeControlError::Clock(
                DocumentClockError::Overflow
            ))
        );
    }

    #[test]
    fn input_control_and_navigation_invalidate_capture_authority() {
        let clock = controlled_capture_clock();
        let fence = DocumentProducerFence::with_execution_ledger(clock.execution_ledger());
        let source_snapshot = || {
            DocumentSettlementSourceSnapshot::new_internal(
                DocumentSettlementSourceEpoch::new(0),
                settled_collector_sources(),
            )
        };
        let mut state = ControlledDocumentTimeState::default();
        let commands = [
            DocumentTimeControlCommand::Observe,
            DocumentTimeControlCommand::DriveOneTurn,
            DocumentTimeControlCommand::PrepareCapture(capture_surface()),
        ];
        for command in commands {
            let issued =
                issue_test_capture_precondition(&mut state, &clock, &fence, source_snapshot());
            begin_controlled_document_time_command(&mut state, &command);
            assert!(matches!(
                state.consume_capture_precondition(&issued),
                Err(DocumentTimeControlError::CapturePreconditionUnavailable { .. })
            ));
        }

        let advance_fixture = GuardedAdvanceFixture::new();
        let issued = issue_test_capture_precondition(&mut state, &clock, &fence, source_snapshot());
        begin_controlled_document_time_command(
            &mut state,
            &DocumentTimeControlCommand::AdvanceTo(Box::new(advance_fixture.token)),
        );
        assert!(matches!(
            state.consume_capture_precondition(&issued),
            Err(DocumentTimeControlError::CapturePreconditionUnavailable { .. })
        ));

        let checkpoint_1 = DocumentProducerCheckpoint::ZERO.checked_next().unwrap();
        let checkpoint_2 = checkpoint_1.checked_next().unwrap();
        let revision = capture_revision(&clock, &fence, 0, settled_collector_sources());
        assert!(
            !state
                .capture_quiet_state
                .observe(checkpoint_1, revision.clone(), true)
                .unwrap()
                .1
        );
        assert!(
            state
                .capture_quiet_state
                .observe(checkpoint_2, revision.clone(), true)
                .unwrap()
                .1
        );

        // A control command invalidates only issued authority; it preserves already-proven quiet
        // history at the same checkpoint.
        begin_controlled_document_time_command(&mut state, &DocumentTimeControlCommand::Observe);
        assert!(
            state
                .capture_quiet_state
                .observe(checkpoint_2, revision, true)
                .unwrap()
                .1
        );

        let issued = issue_test_capture_precondition(&mut state, &clock, &fence, source_snapshot());
        state.record_ordinary_inputs(1);
        state.invalidate_capture_authority();
        assert!(matches!(
            state.consume_capture_precondition(&issued),
            Err(DocumentTimeControlError::CapturePreconditionUnavailable { .. })
        ));
        let after_input = capture_revision(&clock, &fence, 1, settled_collector_sources());
        let checkpoint_3 = checkpoint_2.checked_next().unwrap();
        assert!(
            !state
                .capture_quiet_state
                .observe(checkpoint_3, after_input, true)
                .unwrap()
                .1,
            "ordinary input resets candidate history"
        );

        let issued = issue_test_capture_precondition(&mut state, &clock, &fence, source_snapshot());
        state.invalidate_capture_authority();
        assert!(
            matches!(
                state.consume_capture_precondition(&issued),
                Err(DocumentTimeControlError::CapturePreconditionUnavailable { .. })
            ),
            "navigation/authority loss invalidates the issued precondition"
        );
    }

    #[test]
    fn superseded_and_consumed_capture_preconditions_are_single_use() {
        let fixture = GuardedAdvanceFixture::new();
        let mut state = ControlledDocumentTimeState::default();
        let issue = |state: &mut ControlledDocumentTimeState| {
            state
                .issue_capture_precondition(
                    &control_target(),
                    &fixture.clock,
                    fixture.clock.now(),
                    0,
                    0,
                    false,
                    fixture.token.producers(),
                    fixture.execution_ledger.observation(),
                    None,
                    DocumentSettlementSourceSnapshot::new_internal(
                        DocumentSettlementSourceEpoch::new(0),
                        Vec::new(),
                    ),
                    vec![DocumentCaptureDocumentEpoch {
                        pipeline_id: TEST_PIPELINE_ID,
                        script_rendering_epoch: Epoch::default(),
                        readiness_blockers: Vec::new(),
                    }],
                    capture_surface(),
                )
                .unwrap()
        };

        let first = issue(&mut state);
        let second = issue(&mut state);
        assert!(matches!(
            state.consume_capture_precondition(&first),
            Err(DocumentTimeControlError::StaleCapturePrecondition {
                expected,
                observed,
            }) if expected == second.id() && observed == first.id()
        ));
        assert!(matches!(
            state.consume_capture_precondition(&second),
            Err(DocumentTimeControlError::CapturePreconditionUnavailable { .. })
        ));

        let successful = issue(&mut state);
        assert_eq!(state.consume_capture_precondition(&successful), Ok(()));
        assert!(matches!(
            state.consume_capture_precondition(&successful),
            Err(DocumentTimeControlError::CapturePreconditionUnavailable { .. })
        ));
    }

    #[test]
    fn consume_command_preserves_then_takes_the_exact_candidate_without_page_work_classification() {
        let clock = controlled_capture_clock();
        let fence = DocumentProducerFence::with_execution_ledger(clock.execution_ledger());
        let mut state = ControlledDocumentTimeState::default();
        let candidate = issue_test_capture_precondition(
            &mut state,
            &clock,
            &fence,
            DocumentSettlementSourceSnapshot::new_internal(
                DocumentSettlementSourceEpoch::new(0),
                settled_collector_sources(),
            ),
        );
        let command = DocumentTimeControlCommand::ConsumeCapture(Box::new(
            DocumentCaptureConsumeRequest::new_internal(
                Box::new(candidate.clone()),
                test_presentation_ticket(&candidate),
            ),
        ));

        begin_controlled_document_time_command(&mut state, &command);
        assert_eq!(
            state.validate_capture_precondition(&candidate),
            Ok(()),
            "ConsumeCapture bypasses blanket candidate invalidation"
        );
        assert!(command_requires_exact_target_before_action(&command));
        assert!(!matches!(command, DocumentTimeControlCommand::DriveOneTurn));
        assert_eq!(state.consume_capture_precondition(&candidate), Ok(()));
        assert!(matches!(
            state.consume_capture_precondition(&candidate),
            Err(DocumentTimeControlError::CapturePreconditionUnavailable { .. })
        ));
    }

    #[test]
    fn consume_handler_returns_before_page_turn_or_checkpoint_code() {
        let source = include_str!("script_thread.rs");
        let dispatcher = source
            .split("fn execute_controlled_document_time_request(")
            .nth(1)
            .unwrap()
            .split("fn handle_controlled_document_time(")
            .next()
            .unwrap();
        let consume_return = dispatcher
            .find("DocumentTimeControlCommand::ConsumeCapture(consume)")
            .unwrap();
        let checkpoint_tail = dispatcher.find("let before_checkpoint").unwrap();
        assert!(consume_return < checkpoint_tail);

        let handler = source
            .split("fn execute_capture_consume(")
            .nth(1)
            .unwrap()
            .split("/// Conditionally advance one exact timer")
            .next()
            .unwrap();
        for forbidden in [
            "process_one_controlled_event(",
            "finish_event_loop_turn(",
            "perform_a_microtask_checkpoint(",
            "validate_and_advance_from(",
            "activate_due_timer(",
            "queue_controlled_page_event(",
        ] {
            assert!(
                !handler.contains(forbidden),
                "capture consume must not invoke {forbidden}"
            );
        }

        let first_pass = handler.find("self.validate_capture_consume_pass(").unwrap();
        let snapshot = handler
            .find(".build_cached_layout_debug_snapshot(")
            .unwrap();
        let second_pass = handler[first_pass + 1..]
            .find("self.validate_capture_consume_pass(")
            .map(|offset| first_pass + 1 + offset)
            .unwrap();
        assert!(first_pass < snapshot && snapshot < second_pass);

        let pass = source
            .split("fn validate_capture_consume_pass(")
            .nth(1)
            .unwrap()
            .split("fn execute_capture_consume(")
            .next()
            .unwrap();
        let full_observation = pass.find("self.capture_consume_observation(").unwrap();
        let final_input_drain = pass.find("self.drain_ready_controlled_inputs()").unwrap();
        let producer_match = pass.find("producer_fence.with_matching_snapshot(").unwrap();
        assert!(full_observation < final_input_drain && final_input_drain < producer_match);
    }

    #[test]
    fn caller_candidate_mutations_fail_closed_and_consume_retained_authority() {
        #[derive(Clone, Copy, Debug)]
        enum Mutation {
            Id,
            Target,
            ClockId,
            Now,
            InputRevision,
            PendingEvents,
            InputSaturation,
            Producers,
            Execution,
            Deadline,
            Sources,
            Documents,
            Surface,
        }

        let mutations = [
            Mutation::Id,
            Mutation::Target,
            Mutation::ClockId,
            Mutation::Now,
            Mutation::InputRevision,
            Mutation::PendingEvents,
            Mutation::InputSaturation,
            Mutation::Producers,
            Mutation::Execution,
            Mutation::Deadline,
            Mutation::Sources,
            Mutation::Documents,
            Mutation::Surface,
        ];
        for mutation in mutations {
            let clock = controlled_capture_clock();
            let fence = DocumentProducerFence::with_execution_ledger(clock.execution_ledger());
            let mut state = ControlledDocumentTimeState::default();
            let candidate = issue_test_capture_precondition(
                &mut state,
                &clock,
                &fence,
                DocumentSettlementSourceSnapshot::new_internal(
                    DocumentSettlementSourceEpoch::new(0),
                    settled_collector_sources(),
                ),
            );
            let mut id = candidate.id();
            let mut target = candidate.target().clone();
            let mut clock_id = candidate.clock_id();
            let mut now = candidate.now();
            let mut input_revision = candidate.input_revision();
            let mut pending_events = candidate.pending_events();
            let mut input_batch_saturated = candidate.input_batch_saturated();
            let mut producers = candidate.producers();
            let mut execution = candidate.execution();
            let mut next_deadline = candidate.next_deadline();
            let mut sources = candidate.sources().clone();
            let mut documents = candidate.documents().to_vec();
            let mut surface = candidate.surface();

            match mutation {
                Mutation::Id => id = DocumentCapturePreconditionId::new(id.get() + 1),
                Mutation::Target => target.fully_active_pipelines.clear(),
                Mutation::ClockId => clock_id = controlled_capture_clock().id(),
                Mutation::Now => now = DocumentTime::from_nanos(now.as_nanos() + 1),
                Mutation::InputRevision => input_revision += 1,
                Mutation::PendingEvents => pending_events = 1,
                Mutation::InputSaturation => input_batch_saturated = true,
                Mutation::Producers => {
                    producers.checkpoint = producers.checkpoint.checked_next().unwrap()
                },
                Mutation::Execution => execution.counters.ordinary_tasks += 1,
                Mutation::Deadline => {
                    next_deadline = Some(GuardedAdvanceFixture::new().token.deadline())
                },
                Mutation::Sources => {
                    sources = DocumentSettlementSourceSnapshot::new_internal(
                        DocumentSettlementSourceEpoch::new(sources.source_epoch().get() + 1),
                        sources.sources().to_vec(),
                    )
                },
                Mutation::Documents => documents[0].script_rendering_epoch = Epoch(1),
                Mutation::Surface => {
                    surface = DocumentCaptureSurfaceFingerprint::new(
                        Size2D::<i32, DeviceIndependentPixel>::new(801, 600),
                        Box2D::new(Point2D::new(0, 0), Point2D::new(801, 600)),
                        1.0,
                    )
                    .unwrap()
                },
            }
            let observed = DocumentCapturePrecondition::new_internal(
                id,
                target,
                clock_id,
                now,
                input_revision,
                pending_events,
                input_batch_saturated,
                producers,
                execution,
                next_deadline,
                sources,
                documents,
                surface,
            );
            assert!(
                matches!(
                    state.validate_capture_precondition(&observed),
                    Err(DocumentTimeControlError::StaleCapturePrecondition { .. })
                ),
                "candidate mutation {mutation:?} must fail closed"
            );
            assert!(matches!(
                state.validate_capture_precondition(&candidate),
                Err(DocumentTimeControlError::CapturePreconditionUnavailable { .. })
            ));
        }
    }

    #[test]
    fn paint_ticket_mutations_and_layout_epoch_mismatch_fail_closed() {
        #[derive(Clone, Copy, Debug)]
        enum Mutation {
            Candidate,
            Target,
            Pipeline,
            Epoch,
            Surface,
        }

        let clock = controlled_capture_clock();
        let fence = DocumentProducerFence::with_execution_ledger(clock.execution_ledger());
        let mut state = ControlledDocumentTimeState::default();
        let candidate = issue_test_capture_precondition(
            &mut state,
            &clock,
            &fence,
            DocumentSettlementSourceSnapshot::new_internal(
                DocumentSettlementSourceEpoch::new(0),
                settled_collector_sources(),
            ),
        );
        let exact = test_presentation_ticket(&candidate);
        let exact_request =
            DocumentCaptureConsumeRequest::new_internal(Box::new(candidate.clone()), exact.clone());
        assert_eq!(
            validate_capture_consume_request(&exact_request, &control_target()),
            Ok((TEST_PIPELINE_ID, Epoch::default()))
        );
        assert_eq!(validate_capture_layout_epoch(Epoch(9), 9), Ok(Epoch(9)));
        assert_eq!(
            validate_capture_layout_epoch(Epoch(9), 10),
            Err(DocumentTimeControlError::CaptureLayoutEpochMismatch {
                expected: Epoch(9),
                observed: Epoch(10),
            })
        );

        let other_pipeline = servo_base::id::PipelineId {
            namespace_id: TEST_PIPELINE_ID.namespace_id,
            index: Index::new(404).unwrap(),
        };
        for mutation in [
            Mutation::Candidate,
            Mutation::Target,
            Mutation::Pipeline,
            Mutation::Epoch,
            Mutation::Surface,
        ] {
            let mut candidate_id = candidate.id();
            let mut target = control_target();
            let mut pipeline_id = TEST_PIPELINE_ID;
            let mut epoch = Epoch::default();
            let mut surface = capture_surface();
            match mutation {
                Mutation::Candidate => {
                    candidate_id = DocumentCapturePreconditionId::new(candidate.id().get() + 1)
                },
                Mutation::Target => target.fully_active_pipelines.clear(),
                Mutation::Pipeline => pipeline_id = other_pipeline,
                Mutation::Epoch => epoch = Epoch(1),
                Mutation::Surface => {
                    surface = DocumentCaptureSurfaceFingerprint::new(
                        Size2D::<i32, DeviceIndependentPixel>::new(801, 600),
                        Box2D::new(Point2D::new(0, 0), Point2D::new(801, 600)),
                        1.0,
                    )
                    .unwrap()
                },
            }
            let ticket = DocumentPaintPresentationTicket::new_internal(
                exact.id(),
                candidate_id,
                target,
                pipeline_id,
                epoch,
                surface,
                exact.presentation_generation(),
                exact.publish_generation(),
            );
            let request =
                DocumentCaptureConsumeRequest::new_internal(Box::new(candidate.clone()), ticket);
            assert_eq!(
                validate_capture_consume_request(&request, &control_target()),
                Err(DocumentTimeControlError::CapturePresentationMismatch),
                "ticket mutation {mutation:?} must fail closed"
            );
        }
    }

    #[test]
    fn input_and_token_sequences_fail_closed_on_checked_overflow() {
        let mut input_state = ControlledDocumentTimeState {
            input_revision: u64::MAX,
            ..ControlledDocumentTimeState::default()
        };
        input_state.record_ordinary_inputs(1);
        assert_eq!(
            input_state.input_revision(),
            Err(DocumentTimeControlError::InputRevisionOverflow)
        );

        let fixture = GuardedAdvanceFixture::new();
        let mut token_state = ControlledDocumentTimeState {
            next_advance_token_id: u64::MAX,
            ..ControlledDocumentTimeState::default()
        };
        assert!(matches!(
            token_state.issue_advance_token(
                &control_target(),
                &fixture.clock,
                fixture.clock.now(),
                fixture.token.deadline(),
                0,
                false,
                fixture.token.producers(),
            ),
            Err(DocumentTimeControlError::AdvanceTokenSequenceOverflow)
        ));
    }

    #[test]
    fn exact_conditional_advance_moves_once_then_activates_one_timer() {
        let mut fixture = GuardedAdvanceFixture::new();
        let token = fixture.token.clone();

        fixture
            .attempt(&token, &control_target(), 0, false)
            .unwrap();
        assert_eq!(fixture.clock.now(), token.deadline().deadline);
        assert_eq!(fixture.callbacks.load(Ordering::SeqCst), 0);

        fixture
            .scheduler
            .activate_due_timer(token.deadline())
            .unwrap();
        assert_eq!(fixture.callbacks.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.scheduler.finite_deadline_snapshot().unwrap(), None);
    }

    #[test]
    fn drive_can_reconcile_a_queued_navigation_transition_before_exact_validation() {
        assert!(!command_requires_exact_target_before_action(
            &DocumentTimeControlCommand::DriveOneTurn
        ));
        assert!(command_requires_exact_target_before_action(
            &DocumentTimeControlCommand::Observe
        ));
    }

    #[test]
    fn producer_stability_restarts_when_the_control_target_changes() {
        let fence = DocumentProducerFence::default();
        let first_checkpoint = DocumentProducerCheckpoint::ZERO.checked_next().unwrap();
        let second_checkpoint = first_checkpoint.checked_next().unwrap();
        let third_checkpoint = second_checkpoint.checked_next().unwrap();
        let mut observer = ControlledDocumentProducerObserver::default();
        let first_target = control_target();
        let mut second_target = first_target.clone();
        second_target.webview_epoch = Epoch(1);

        assert!(matches!(
            observer
                .observe_with(&first_target, first_checkpoint, None, |observer| {
                    observer.observe(&fence, first_checkpoint)
                })
                .unwrap(),
            DocumentProducerObservation::FirstEmpty(_)
        ));
        assert!(matches!(
            observer.observe_with(&second_target, first_checkpoint, None, |observer| {
                observer.observe(&fence, first_checkpoint)
            }),
            Err(DocumentProducerFenceError::StaleCheckpoint {
                previous,
                observed,
            }) if previous == first_checkpoint && observed == first_checkpoint
        ));
        assert!(matches!(
            observer
                .observe_with(&second_target, second_checkpoint, None, |observer| {
                    observer.observe(&fence, second_checkpoint)
                })
                .unwrap(),
            DocumentProducerObservation::FirstEmpty(_)
        ));
        assert!(matches!(
            observer
                .observe_with(&second_target, third_checkpoint, None, |observer| {
                    observer.observe(&fence, third_checkpoint)
                })
                .unwrap(),
            DocumentProducerObservation::StableEmpty(_)
        ));
    }

    #[test]
    fn producer_stability_restarts_after_unobserved_transient_target_change() {
        let fence = DocumentProducerFence::default();
        let first_checkpoint = DocumentProducerCheckpoint::ZERO.checked_next().unwrap();
        let second_checkpoint = first_checkpoint.checked_next().unwrap();
        let third_checkpoint = second_checkpoint.checked_next().unwrap();
        let mut observer = ControlledDocumentProducerObserver::default();
        let target = control_target();

        assert!(matches!(
            observer
                .observe_with(&target, first_checkpoint, None, |observer| {
                    observer.observe(&fence, first_checkpoint)
                })
                .unwrap(),
            DocumentProducerObservation::FirstEmpty(_)
        ));

        // Validation of an intermediate target failed before an observation could be emitted.
        // Returning to the identical target must still require two new fenced observations.
        observer.invalidate();
        assert!(matches!(
            observer
                .observe_with(&target, second_checkpoint, None, |observer| {
                    observer.observe(&fence, second_checkpoint)
                })
                .unwrap(),
            DocumentProducerObservation::FirstEmpty(_)
        ));
        assert!(matches!(
            observer
                .observe_with(&target, third_checkpoint, None, |observer| {
                    observer.observe(&fence, third_checkpoint)
                })
                .unwrap(),
            DocumentProducerObservation::StableEmpty(_)
        ));
    }

    #[test]
    fn producer_stability_restarts_when_controlled_execution_changes() {
        let fence = DocumentProducerFence::default();
        let ledger = DocumentExecutionLedger::new(DocumentExecutionLimits::API2_V1_DEFAULT);
        let target = control_target();
        let mut observer = ControlledDocumentProducerObserver::default();
        let mut checkpoint = DocumentProducerCheckpoint::ZERO;
        let mut observe = |observer: &mut ControlledDocumentProducerObserver| {
            checkpoint = checkpoint.checked_next().unwrap();
            observer
                .observe_with(
                    &target,
                    checkpoint,
                    Some(ledger.observation()),
                    |producer_observer| producer_observer.observe(&fence, checkpoint),
                )
                .unwrap()
        };

        assert!(matches!(
            observe(&mut observer),
            DocumentProducerObservation::FirstEmpty(_)
        ));

        // An admitted ordinary task can change page state without acquiring a producer ticket.
        ledger.begin_ordinary_task().unwrap();
        assert!(matches!(
            observe(&mut observer),
            DocumentProducerObservation::FirstEmpty(_)
        ));
        assert!(matches!(
            observe(&mut observer),
            DocumentProducerObservation::StableEmpty(_)
        ));

        ledger.begin_microtask().unwrap();
        assert!(matches!(
            observe(&mut observer),
            DocumentProducerObservation::FirstEmpty(_)
        ));
        ledger.begin_rendering_opportunity().unwrap();
        assert!(matches!(
            observe(&mut observer),
            DocumentProducerObservation::FirstEmpty(_)
        ));
        ledger.record_mutation_record();
        assert!(matches!(
            observe(&mut observer),
            DocumentProducerObservation::FirstEmpty(_)
        ));
        assert!(matches!(
            observe(&mut observer),
            DocumentProducerObservation::StableEmpty(_)
        ));
    }

    #[test]
    fn successful_web_font_load_dirties_document_before_unblocking_font_ready() {
        let state = Cell::new(0);

        dirty_document_before_unblocking_web_fonts(
            || {
                assert_eq!(state.get(), 0);
                state.set(1);
            },
            || {
                assert_eq!(state.get(), 1);
                state.set(2);
            },
        );

        assert_eq!(state.get(), 2);
    }

    #[test]
    fn rendering_opportunity_delay_uses_checked_document_time() {
        let target = Duration::from_millis(20);

        assert_eq!(
            remaining_rendering_opportunity_delay(
                Some(DocumentTime::from_nanos(10_000_000)),
                DocumentTime::from_nanos(15_000_000),
                target,
            ),
            Ok(Duration::from_millis(15))
        );
        assert_eq!(
            remaining_rendering_opportunity_delay(None, DocumentTime::ZERO, target),
            Ok(Duration::ZERO)
        );
        assert_eq!(
            remaining_rendering_opportunity_delay(
                Some(DocumentTime::from_nanos(2)),
                DocumentTime::from_nanos(1),
                target,
            ),
            Err(DocumentClockError::TimeMovedBackwards {
                current: DocumentTime::from_nanos(2),
                requested: DocumentTime::from_nanos(1),
            })
        );
    }

    #[test]
    fn renderer_ticks_cannot_activate_controlled_rendering() {
        let controlled = DocumentClock::new(DocumentClockConfiguration::Controlled {
            initial_time_ns: 0,
            unix_time_origin_ns: timers::DocumentUnixTime::default(),
            execution_limits: None,
        });

        assert!(!renderer_may_drive_rendering(&controlled));
        assert!(renderer_may_drive_rendering(&DocumentClock::default()));
    }
}
