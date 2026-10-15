# JPEG replay and orientation

Native scene replay accepts bounded 8-bit Huffman baseline and progressive JPEG
with grayscale, RGB or YCbCr samples. It decodes transiently into the existing
opaque image-paint path. Canonical JPEG bytes, content hashes, scene bounds and
embedded profiles remain unchanged. CMYK/YCCK, arithmetic coding and unsupported
sample representations are outside this raster profile.

Embedded RGB and grayscale ICC profiles use the existing bounded CMS conversion
to sRGB with relative-colorimetric intent and CICP transfer overrides disabled.
Malformed, incomplete, duplicate or unsupported profiles fail without unprofiled
fallback. Admission limits profiles to 4 MiB, CLUTs to 1 MiB, tone-response tables
to 65,536 elements and ICC segments to 254. The segment limit matches the PDF
backend's metadata decoder; preview must not convert a profile that PDF discards.

Existing encoded-byte, image-dimension, decoded-pixel and document-cache limits
remain. JPEG additionally limits scans to 100 and checks a conservative 256 MiB
working-buffer reservation before decode. The reservation accounts for padded
sampling/coefficient storage, pixel buffers, row scratch and fixed overhead; it
is an admission policy, not a total-process memory or latency guarantee. Decoder
and sample buffers are dropped before an additional oriented pixmap is created.

Both adapters apply the retained EXIF orientation inside unchanged canonical
bounds. Preview orients decoded samples; PDF retains the original encoded JPEG
and applies an equivalent orthogonal paint transform. Layout has already handled
intrinsic axis swapping for orientations 5–8; explicit CSS bounds stay authored.
Missing, invalid or malformed orientation follows the controlled image decoder's
identity fallback. This fixes the earlier PDF behavior that could place raw
pixels into a box laid out with rotated intrinsic dimensions.

Focused executable checks are the `scene_raster` and `scene_pdf` native integration
targets, the shared orientation unit test and the API2 JPEG adapter test. Fixtures
cover baseline/progressive color and grayscale, 4:4:4/4:2:2/4:2:0 sampling, color
profiles, all eight orientations, scaling, clipping, paint order and resource
caching. Admission controls cover malformed data, metadata and allocation limits.

Qualification must additionally render authored asymmetric images at intrinsic
and explicit CSS sizes through the actual controlled runtime, then independently
check native pages and the frozen PDF. Record original resource hashes, canonical
integer bounds, tool/source/binary identities and wrong-orientation controls.
Independent decoder/color checks need predeclared tolerances and retained failures.
These checks do not enlarge the image-excluded [Cairo96 reference
contract](adr/0020-cairo96-reference-profile.md), promise arbitrary JPEG fidelity,
qualify another platform or publish a release.
