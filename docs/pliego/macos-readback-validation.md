# Fail-closed framebuffer readback

Framebuffer readback previously logged a GL error and still constructed an image.
Gleam 0.15.1's allocating read helper also left the destination uninitialized
before GL wrote into it. A failed read could therefore become a successful image
whose bytes had not been written by GL.

The shared paint helper now allocates initialized RGBA storage, checks signed
dimension arithmetic, and returns `None` on a GL error. Existing controlled
capture handling maps that result to `ReadbackFailed`, then
`CONTROLLED_PAINT_FINALIZE_FAILED`, a failed API2 result with no delivery and exit
1. The warning is retained. This is separate from the optional clip-mask fix,
whose diagnostic occurred without a GL error.

## Regression evidence

On macOS 26.6 (25G5028f), Apple M3 Pro / arm64, Rust 1.95.0:

```sh
cargo test -p servo-paint-api --lib --locked --offline \
  --profile checked-release rendering_context::test::test_read_pixels \
  -- --nocapture --test-threads=1
```

The new test creates a real framebuffer without attachments, verifies the
incomplete status and `INVALID_FRAMEBUFFER_OPERATION`, and requires the helper
to reject the capture. The existing exact 16x16 RGBA test remains the success
control. Cleanup happens before assertions.

The safe red baseline used initialized storage with the original warn-only
behavior, avoiding intentional reads of uninitialized bytes. Its valid-read
control passed and its incomplete-framebuffer case failed. Adding the rejection
returned both tests to passing. The red baseline is not the unchanged old code.
Independent source and caller-propagation review found no actionable defect.

Task-local raw logs, source hashes, the red preparation, final patch and review
are retained beside the checkout in `pliego-macos-validation`, starting with
`readback-fix-results.md` and `readback-independent-review.md`.

## Limits

These two tests exercise actual macOS arm64 GL readback. They do not inject an
end-to-end API2 failure or prove other GPUs, architectures, readers or operating
systems. Full executable checks must identify their own built commit and binary
hash. Buffer initialization adds a zero-fill; performance was not measured.
The unrelated pre-existing rustfmt difference near the context flags remains
unchanged. No release-readiness claim follows from this fix.
