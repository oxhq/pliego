# ADR 0016: Krilla as the initial DocumentScene PDF backend

- Status: Accepted
- Date: 2026-07-19

## Context

Pliego needs a mature PDF foundation that consumes `DocumentScene` without reshaping text or
performing a second layout. The first backend must accept positioned glyphs and exact font
resources, preserve Unicode selection, draw vector paths and images, and add link annotations.
Writing a PDF serializer is explicitly outside the initial scope.

The scene carries validated glyph-to-source byte ranges and the adapter maps them to Krilla's
positioned-glyph API. The workspace dependency policy admits Krilla's graph through two exact,
removable yoke exceptions, and the distribution notice inventories Krilla's adapted sources.

## Decision

Use Krilla 0.8.2 with only its raster-image support:

```toml
krilla = { version = "0.8.2", default-features = false, features = ["raster-images"] }
```

The adapter does the following:

- calls `Surface::draw_glyphs` with scene glyph IDs, positions, source text, and validated UTF-8
  cluster ranges; it does not invoke Krilla's simple-text shaping path;
- constructs each font from the scene's exact bytes, face index, and variation coordinates;
- maps scene paths, images, and links directly to Krilla surfaces and annotations; and
- converts CSS pixels to PDF points exactly once inside the adapter so PDF choices cannot affect
  layout or scene geometry.

For a small opaque multicolor PNG grid, the adapter may paint exact-color rectangles
through Krilla instead of an image XObject. This applies only to static 8-bit RGB/RGBA
PNGs with 2-16 texels, at least two colors, fully opaque samples, and only IHDR, IDAT
and IEND chunks. Each placement must have an exact integer CSS origin and positive
integer CSS texel dimensions, lie entirely inside the physical page, and have exactly
representable PDF edges. No coordinate snapping or color fitting is applied.

The original image remains cached for other placements. Optional decoding failures,
ineligible inputs and exhausted optimization budgets retain the existing image path;
the ordinary image admission limits still apply. Extra work is bounded to 1 MiB of
candidate inspection, 4,096 cached texels and 4,096 emitted rectangles per document,
with at most 4 KiB of encoded input per candidate. This encoding is selected during
a new PDF generation. Preview and resolution replay never rewrite a retained PDF
or alter the canonical image operation or resource bytes.

Krilla's positioned-glyph API delegates bidi, fallback, shaping, and layout to the caller. Its
glyph-to-text mapping emits `ToUnicode` data and uses `ActualText` where one-to-one mapping is not
sufficient. This matches Pliego's retained-layout boundary.

Primary implementation references are the tagged
[`draw_glyphs`](https://github.com/LaurenzV/krilla/blob/3ffdf0588cf98050aad6edba51ca70162e1fb5b5/crates/krilla/src/surface.rs#L270-L367),
[`Glyph`](https://github.com/LaurenzV/krilla/blob/3ffdf0588cf98050aad6edba51ca70162e1fb5b5/crates/krilla/src/text/glyph/mod.rs#L88-L183), and
[`Font`](https://github.com/LaurenzV/krilla/blob/3ffdf0588cf98050aad6edba51ca70162e1fb5b5/crates/krilla/src/text/font.rs#L27-L45)
contracts at commit `3ffdf0588cf98050aad6edba51ca70162e1fb5b5`.

## Dependency-policy gates

Krilla 0.8.2 declares Rust 1.92 while the Servo workspace declares Rust 1.88. The Pliego package
therefore declares Rust 1.92 without raising the Servo-wide declaration.

Krilla also requires `yoke` 0.8 and `yoke-derive` 0.8 while the workspace retains 0.7.5.
`cargo deny check bans` permits those duplicates through documented, version-specific exceptions.
Both exceptions say to remove them when Servo's ICU4X graph reaches yoke 0.8 or Krilla no longer
requires it.

Krilla is MIT OR Apache-2.0. Its NOTICE identifies adapted MPL and Apache code and must be included
in Pliego's distribution notice inventory.

## Security boundary

Before calling the backend, scene validation must reject cluster ranges that are out of bounds or
not UTF-8 boundaries. The adapter must enforce resource-size and decoded-image limits, apply an
explicit link-scheme policy, and return a typed failure when font embedding rights prohibit output.
Because Krilla subsets embedded fonts, restricted-license, no-subsetting, and bitmap-only `fsType`
flags are rejected before serialization. Backend panics or silent omission are not compatibility
behavior.

## Rejected alternatives

- `pdf-writer` and `lopdf` expose serialization building blocks but leave Pliego implementing the
  required font, Unicode, graphics, annotation, and object policy.
- `resvg`, Typst, and Cairo introduce a second rendering/layout model or discard the document
  semantics required by the canonical scene.

## Acceptance evidence

The dependency-policy exceptions and distribution notice inventory pass `cargo deny check bans
licenses sources`. The focused Linux `DocumentScene -> PDF` test covers the page box, ToUnicode
mappings, embedded font, vector path, image object, link annotation, repeat-byte determinism, and
typed failures for absent mappings and unsafe resources.

## References

- [`ports/pliego/src/scene.rs`](../../../ports/pliego/src/scene.rs)
- [Krilla 0.8.2 package](https://crates.io/crates/krilla/0.8.2)
- [Krilla repository at the reviewed tag](https://github.com/LaurenzV/krilla/tree/3ffdf0588cf98050aad6edba51ca70162e1fb5b5)
