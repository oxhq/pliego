# Aureus manufacturing table continuation fixture

This separate track extends the original capture008 work order to 120 component
rows. It supplies a long operational table case; it is an explicitly adapted frozen
HTML input, not a newly executed Aureus application action, manufacturing workflow,
independent adoption or completed renderer qualification. The original one-page
fixture, hashes and oracle remain unchanged.

The source is Aureus at `d7e0ad85ae8fdea91d1cb1895a81000c332e830c`, using the
retained `PrintMOAction` and `print-mo.blade.php`. Original source, action/workflow
observations, captured HTML, fonts and licenses are retained as historical inputs
under `fixtures/manufacturing-multipage-120/source`, `resources` and `licenses`.
The retained original manifest has SHA-256
`c58282ccb1ac1b15d5dbae801c6c94f4a66865890d346779499ab952e7b2a7df`.

Only two shared adaptations are made to the original font-closed HTML:

- Replace the component table's three-row `tbody` with `MP0001` through `MP0120`
  in ascending order. Per-unit quantities cycle through 2, 1 and 0.5. The unchanged
  five-unit production quantity gives required and consumed amounts 10.00, 5.00
  and 2.50, calculated with Decimal arithmetic.
- Replace the two literal `1 / 1` labels with `Report`. Those source literals were
  not physical page counters. The header and footer retain their normal-flow
  placement; no fixed table or new page-counter implementation is introduced.

All CSS, table structure outside that `tbody`, dates, product, quantity, two original
operation rows and three Code128 bar sequences are unchanged. This includes the
barcode generator's zero-width terminal boxes. The three barcodes remain in the
introductory first-page content; this track does not cover barcodes on later pages.
No font is substituted. The original two font programs and the project, font,
renderer and barcode licenses are copied byte-for-byte and inventoried.

`manufacturing_multipage_corpus.py` generates a fresh directory deterministically
and validates every file, its origin and the exact declared derivation. It renders
no Blade/PDF and does not boot the application or database. To reproduce source
fixture bytes, choose a fresh output directory:

```sh
python -B manufacturing_multipage_corpus.py --output /absolute/fresh/corpus
python -B manufacturing_multipage_test.py
```

Both providers must receive identical frozen HTML, source fonts and exact request
geometry: A4 portrait `47622x67351au`, margins `2721,2721,2721,2721au`. The existing
Aureus adapter retains dompdf 3.1.6/Laravel-dompdf 3.1.2 and its original pinned
options, 96 DPI, remote resources disabled and font subsetting disabled. The new
input hash adds one allowlisted profile; it changes no existing profile.

The separate multipage oracle reads every PDF page. Acceptance requires 2–12
nonblank A4 pages, all 120 complete rows exactly once in cross-page order, exact
quantities, nonoverlapping in-bounds row text, a repeated component table header on
each fragment, the original operation facts, a final footer after the last row and
the three independently decoded checksum-valid Code128 values in source order.
The unchanged normal-flow footer may occupy one additional final page containing
only its exact original date, company and neutral label.
It rasterizes every page at 200 DPI, one page at a time, with at most four million
pixels per page; unexpected later-page barcodes reject. Provider-specific original
font/scene/subset verification uses the existing font verifier.

```sh
python -B manufacturing_multipage_oracle.py --provider dompdf \
  --pdf /absolute/original-provider.pdf --poppler-dir /absolute/poppler/bin \
  --output /absolute/fresh/original-oracle
python -B manufacturing_multipage_oracle.py --provider pliego \
  --pdf /absolute/delivery/document.pdf --scene /absolute/delivery/scene.json \
  --bundle /absolute/delivery/bundle.json --poppler-dir /absolute/poppler/bin \
  --output /absolute/fresh/candidate-oracle
```

No dependencies are installed by these commands. Use the existing pinned barcode,
Pillow, pypdf and fonttools requirements in a separately approved environment.
Each actual PDF run retains all-page text/raster/barcode observations, original font
proof, tool identities, input/PDF hashes and damaged-observation controls targeting
late-page rows, quantities, order, headers, clipping and barcode integrity. Synthetic
unit observations are deliberately labelled; they are not a rendered reference.

The providers may choose different page counts and row breaks. A layout fingerprint
is only a same-environment recurrence check. Actual all-page visual inspection,
new-candidate native replay, storage/readback, performance, matching-preview fidelity
and release gates remain separate. `benchmarkQualified` remains false; no timing or
successful native/legacy render is established by adding this fixture.
