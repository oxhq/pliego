# Bounded native PNG fixture checks

The initial native preview admits PNG resources, including alpha. The separate
[PNG96 fixture suite](../../ports/pliego/tests/png96/README.md) tests specific image
cases at ordinary 96 DPI without changing [ADR 0020](adr/0020-cairo96-reference-profile.md)
or its existing text/rectangle acceptance inventory.

The authored fixture covers fractional opaque placement, half-alpha over color,
fully transparent pixels with hidden RGB, palette orientation and original,
integer and nonuniform image sizes. Independent source pixels, geometry, sampling,
coverage and source-over arithmetic constrain every rendered pixel. Actual native
outputs and independently rasterized frozen PDFs must satisfy the declared byte
limit; geometry, missing/swapped/corrupted-image and paint-order controls must
demonstrate discrimination. No replicated pixels count as rendering qualification.

Run the installed consumer's image and unchanged default workflows, the full native
raster integration target, the original text/rectangle acceptance corpus and
independent review before claiming a candidate passed. Preserve source/binary,
runtime DLLs, PNG bodies, profile/tool identities, failed runs and explicit scope.

These are tested static RGBA8 cases with no color-profile/gamma/animation metadata,
not a general image fidelity promise or release gate. Other PNG variants, codecs,
arbitrary scaling, transforms and higher DPI remain outside this evidence.

The PDF exporter can represent a small opaque multicolor PNG grid as exact-color
rectangles under the strict placement and resource limits in
[ADR 0016](adr/0016-document-scene-pdf-backend.md). Uniform, translucent, profiled,
animated, fractionally placed, clipped or over-budget images retain the ordinary
image encoder. Integer CSS cell edges align at native scales 1-4, but this geometric
property does not establish reader equivalence at those scales. A candidate still
requires actual native and independently rasterized frozen-PDF checks. This encoding
does not extend the image-excluded [ADR 0020](adr/0020-cairo96-reference-profile.md)
inventory, qualify other reader DPI, or replace existing failed receipts.

ICC conversion has a separate check in
`sdk/laravel/tests/production_png_profile_test.php`. Its consistently rebound
resource closure exercises offline replay without generating another PDF. The
original PDF remains an immutable reference in that control, not a newly generated
matching export. Color qualification must additionally compare a real generation's
native output with independent profile conversion and its frozen PDF. Preserve
alpha, original resource bytes and the selected rendering policy in these checks;
an SDK success receipt alone does not prove correct color conversion.

The native ICC path accepts RGB/RGBA 8-bit PNG samples with an RGB profile that
the bounded CMS parser and transform can handle. It uses the already locked
`moxcms` dependency to convert straight samples to sRGB with relative-colorimetric
intent and CICP transfer overrides disabled. Alpha remains coverage and is
premultiplied only after conversion. Original encoded assets and embedded profiles
remain unchanged for canonical identity and PDF export. Native page PNGs explicitly
declare sRGB; this also changes the encoded bytes of otherwise unchanged pages.

The admitted profile is limited to 4 MiB, its CLUT to 1 MiB and its tone-response
tables to 65,536 elements. PNG decoder temporary/ancillary allocation retains its
64 MiB limit; the smaller accepted-profile limit is not a claim of 4 MiB total
decode memory. Existing image dimension, decoded-byte and document budgets still
apply. Malformed, duplicated, unavailable, over-budget or unsupported profile
transforms fail instead of silently treating the samples as unprofiled RGB.

Independent checks use ordinary sRGB and the repository's swapped-colorant RGB
profile, multiple colors, opaque/half-transparent/transparent samples, and the
original frozen PDF from the same HTML generation. These cases do not establish
arbitrary ICC profile classes, LUT accuracy, 16-bit/gray/indexed ICC input, HDR,
other color metadata, or universal PDF-reader parity. Broader support needs its
own representative reference and resource checks.
