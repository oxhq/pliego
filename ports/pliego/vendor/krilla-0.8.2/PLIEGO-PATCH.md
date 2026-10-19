# Local Krilla 0.8.2 patch

This directory retains the complete crates.io package pinned by the Pliego lockfile
(archive SHA-256 in `PLIEGO-PATCH.json`). Original package files, authorship,
dual MIT/Apache-2.0 declaration, ICC profiles and examples are preserved.
The repository-level upstream license texts and acknowledgement omitted from the
published package are retained separately at `licenses/krilla-0.8.2` in the Pliego
repository and accompany native runtime archives.

One condition in `src/content.rs` is changed: the singleton `Tj` optimization is
used only when `x_offset` is exactly zero. Previously its 0.001em comparison could
discard a retained offset when vertical positions split a run into singleton
groups. Nonzero offsets now use the existing `TJ` path. Its existing 0.000001em
adjustment suppression remains; this patch makes no arbitrary precision claim.

Pliego's adapter, glyph advances/offsets, shaping clusters, native rasterizer and
Krilla's bounding-box calculations are unchanged. `scene_pdf.rs` covers positive
and negative one-app-unit offsets, a backtrack, shared ActualText, and a translucent
synthetic-bold run whose interior glyph needs its original bounding extent.

The local condition change is by the Pliego contributors and uses the package's
same dual license. Replace this copy with a released upstream fix only after the
regression and exact-candidate fidelity gates pass. This is a source patch, not a
claim that upstream shipped the fix.

The tagging adapter also preserves standard PDF 2.0 namespaces: the generated
Document root explicitly uses the PDF 2.0 standard namespace, and Title uses the
standard Title role instead of an unmapped Krilla role. PDF 1.7 keeps its existing
Document role and Title-to-P compatibility mapping. The namespace regressions
check serialization behavior; they do not establish PDF/UA-2 conformance.
The namespace dictionary uses the exact identifier `http://iso.org/pdf2/ssn`
from ISO 32000-2 / WTPDF, rather than the different HTTPS/www identifier emitted
by the pinned pdf-writer helper. Namespace identifiers are not URL aliases.

The explicit `Metadata::pdf_ua_identification(PdfUaIdentification::Ua2_2024)`
declaration writes PDF/UA identification part 2 / revision 2024 and enables
`DisplayDocTitle`. It rejects incompatible PDF version, tagging, tag tree, XMP,
title/language and known invalid text mappings before returning a PDF. Metadata
strings must contain XML 1.0 characters; the raw XMP language token is restricted
to a safe vocabulary. Mandatory `.notdef` and Unicode errors are retained even
without a configured validator, and reject only this explicit declaration.
Ordinary metadata and tagged PDF 2.0 do not request it. These mechanical guards
are not a complete PDF/UA-2 validator and cannot establish authorial correctness;
the declaration remains the caller's responsibility. No PDF/UA-1 validator is
used as a substitute.
