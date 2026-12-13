# Authored PNG checks at 96 DPI

This separate fixture suite checks six actual image paints: an opaque fractional
box, half-alpha PNG over a colored backing, transparent pixels with hidden RGB,
and a four-color image at original, integer and nonuniform sizes. It tests static
RGBA8 PNGs containing only IHDR/IDAT/IEND chunks. It does not enlarge the qualified
[text/rectangle reference profile](../cairo96/README.md).

The expected image is calculated from separately authored source pixels, CSS
geometry, nearest-neighbor pixel-center sampling, exact per-paint area coverage
and ordered sRGB source-over on white. Every page pixel must agree within one
RGB byte, allowing RGBA8 premultiplication and final rounding. No foreground mask,
image-region exemption, resampling or fitted average-error tolerance is used.

Both the native PNG and the frozen PDF independently rendered with the existing
pinned Cairo executable at 96 DPI are checked. This is actual rendering at 96 DPI;
it makes no display-zoom or higher-DPI claim. The native Rust integration tests
also check mixed alpha, transparent RGB, orientation, scaling, paint order and
fractional physical-page clipping against independent arithmetic.

## Reproduction

Use the existing Python/NumPy/Pillow and pinned Cairo environment documented by
the text/rectangle suite. The scripts install nothing. Prepare a fresh fixture:

```text
python ports/pliego/tests/png96/prepare_fixture.py --output NEW_FIXTURE
```

Retain the printed manifest hash. In a newly installed exact-source PHP/Laravel
consumer, run the optional image mode of the existing production workflow:

```text
php vendor/oxhq/pliego-laravel/tests/production_review_test.php \
  PLIEGO_EXE NEW_IMAGE_PROOF AHEM_FONT --png-fixture NEW_FIXTURE/manifest.json
```

Set `PLIEGO_TEST_AUTOLOAD` to that consumer's installed `vendor/autoload.php` and
leave `PLIEGO_TEST_SOURCE_ROOT` unset. Image mode does not load the Ahem font;
the positional argument preserves the existing invocation grammar. Run default
mode separately to prove the original fixture and its pinned scene/PDF unchanged.
The image workflow checks one render through preview/review/storage/download,
changed-generation rejection and missing/swapped/corrupted image resources at SDK
boundaries. Those SDK rejections are separate from native decoder evidence.

Run native controls with the successful generation's retained delivery directory:

```text
php ports/pliego/tests/png96/native_controls.php \
  INSTALLED_AUTOLOAD SOURCE_DELIVERY PLIEGO_EXE sha256:BINARY_HASH \
  NEW_NATIVE_CONTROLS 1 NEW_FIXTURE/assets/palette.png NEW_FIXTURE/manifest.json
```

The native baseline must succeed. Four admission cases must reject without output:
missing image, swapped valid PNG under the old binding, same-size corruption, and
a malformed PNG with consistently updated scene/resource/bundle/request hashes.
Five consistently rebound visual controls must actually render: swapped image,
omitted image, one-pixel displacement, one-pixel width change and changed alpha
paint order. Their original PDF is deliberately held fixed as a negative-control
reference; these are not new valid PDF generations. The pixel checker must reject
each actual rerender against the unchanged authored oracle.

```text
python ports/pliego/tests/png96/check_images.py \
  --proof NEW_IMAGE_PROOF --fixture NEW_FIXTURE/manifest.json \
  --fixture-sha256 sha256:MANIFEST_HASH \
  --native-controls NEW_NATIVE_CONTROLS/controls.json \
  --renderer PLIEGO_EXE --renderer-sha256 sha256:BINARY_HASH \
  --renderer-source FULL_COMMIT --cairo PINNED_PDFTOCAIRO --output NEW_RESULT
```

Use a clean matching source checkout. Precommit checks require staging intended
files and supplying `--dirty-patch` equal to the complete binary Git diff from
HEAD. Preserve failed runs. Native executables need their existing platform
runtime dependencies; copying only the executable does not qualify a package.

`python ports/pliego/tests/png96/selfcheck.py` checks oracle arithmetic only;
it is not renderer qualification. `cargo test -p pliego --test scene_raster`
checks the complete native raster integration target, including resolver caching.

## Limits

A pass applies to these exact assets, paints, source/binary/runtime and tools.
It is not general PNG support qualification. Other bit depths/color types, color
profiles, gamma metadata, APNG, arbitrary resampling, transforms, codecs and image
content require their own evidence. Text/rectangle acceptance, native admission,
SDK delivery, release packaging, cross-platform behavior and Linux accounting
retain separate gates.
