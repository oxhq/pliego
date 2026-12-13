# Obscura document engine integration

The document engine under `document-engine/` is a candidate for Pliego 0.4.
It uses a document-only projection of Obscura and a bounded JavaScript runtime.
The existing Servo build and published SDKs remain the supported public release
until the separate promotion gates pass.

The candidate scope is Linux x86-64 and Windows x86-64. It does not claim macOS,
human assistive-technology testing, arbitrary SVG, or complete RTL pagination.
Document JavaScript is intended for application-owned inputs, not as a sandbox
for hostile content. No network permissions are added to the renderer.

Build and compatibility tests are described in
[`document-engine/BUILD-OBSCURA.md`](BUILD-OBSCURA.md).
For local Laravel integration, use the application-owned SDK and set the
reviewed binary explicitly through `PLIEGO_BINARY`.

Native build verification, dependency and notice audit, artifact signing, and
consumer upgrade/rollback are separate checks. Do not change the stable install
instructions, create a version tag, or mark the managed runtime ready from a
qualification build alone.

## Release order for this scope

1. Build the aligned `0.4.0-rc.1` on GitHub-hosted Linux x64 and Windows x64.
   Keep the four-platform Servo promotion workflow unchanged. Qualification
   archives are Actions artifacts only and are not a release.
2. Finish the native dependency inventory, mandatory third-party notices and
   dependency review before allowing promotion. In particular, do not distribute
   the earlier archive built against Rusty V8 150.4.0 on the strength of a Rust
   registry advisory scan; that does not inspect the linked V8 runtime.
3. In a trusted build of the approved commit on protected `main`, attest the
   exact two archives produced by the signing workflow. Validate the source SHA,
   signer workflow, hosted runner and actual subject bytes with
   `document-engine/tools/verify-release-attestations.py`. A GitHub build attestation
   is signed provenance, not Windows Authenticode. Do not treat a checksum alone
   as a signature, or repackage the archives after attestation.
4. Only then prepare the opt-in native RC and compare the uploaded bytes with
   the attested archives. Generate the exact two-target runtime manifest from
   those bytes; keep `release_ready: false` until direct public download and
   archive validation succeed. Keep 0.3.3 as the stable recommendation.
5. Prepare PHP before Laravel. Publish matching RC tags only when their hosted
   checks pass, then verify Packagist exact refs and dist archives. The Laravel
   public manifest must be byte-identical to the verified native release's
   manifest. Exercise clean public installation, doctor, render, typed failure,
   storage/readback, and rollback on the scoped platforms. A staged source ZIP
   does not substitute for Packagist.

Never replace a tag or release asset after publication.

The hosted qualification candidate currently pins official Rusty V8 158.1.0
for both runners. Its source notice collection is pinned separately from the
older local runtime. This does not establish the complete native link
inventory or that the engine includes all required security fixes. The CI
workflow uploads only verification evidence, not distributable archives.
