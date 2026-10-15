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
