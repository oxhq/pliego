# Operational diagnostics and local artifact inventory

These unreleased 0.4 tools do not publish artifacts, sign statements, install
dependencies or change deployment settings.

## Support report

Run `php artisan pliego:doctor --support-bundle > pliego-support.json` from the
application. It performs one offline smoke transaction. Exit0 means that smoke
passed; exit1 retains the configuration/probe failure as JSON. The existing
human doctor and `--json` health-check envelope remain separate.

The versioned `pliego.support-bundle` object includes SDK/PHP/extension versions,
OS family, the probed engine identity, smoke delivery paths and bundle hash,
or a bounded diagnostic. It does not attach document bytes, dump environment
values, load application credentials or upload anything. It contains local paths
and error text: review the JSON before sharing. A successful smoke is not a
capacity test or a proof that an application's inputs are supported.

Plain PHP applications can call
`Pliego\Php\SupportBundle::collect(new Pliego\Php\Doctor([$binary]), $privateRoot)`
and serialize with `JSON_INVALID_UTF8_SUBSTITUTE | JSON_THROW_ON_ERROR`.

## Archive-bound SBOM and inventory statement

With the existing Cargo/cache and a package executable runnable on this host:

```sh
python python/pliego_artifact_inventory.py \
  --source /path/to/source \
  --archive /path/to/pliego-0.4.0-linux-x86_64.tar.gz \
  --unpacked /path/to/pliego-0.4.0-linux-x86_64 \
  --bundle linux-x86_64 --out /path/to/fresh-sidecars
```

The generator checks the existing release archive contract, requires unchanged
native inputs at source HEAD, verifies every unpacked file against archive bytes,
and checks the executable's source/target/binary identity. It runs only contract
discovery and offline Cargo graph discovery, not a build or HTML render.

- `bom.cdx.json` uses [CycloneDX1.6](https://cyclonedx.org/docs/1.6/json/).
  It inventories the package-specific normal Cargo graph and all bundled files,
  preserving package sources, Cargo license labels, registry crate checksums
  and dependency edges. Cargo normal edges can include proc-macro tooling;
  this is not a linker-level inventory of executed code.
- Vendored native subcomponents are not expanded into separate components.
  External OS libraries remain in `NATIVE-LIBRARIES.txt`. The composition is
  explicitly incomplete; do not advertise a comprehensive host/native SBOM.
- `inventory.intoto.json` follows the
  [in-toto Statement v1](https://github.com/in-toto/attestation/blob/main/spec/v1/statement.md)
  envelope and identifies the archive and SBOM by SHA256. Its project predicate
  type is `https://github.com/oxhq/pliego/artifact-inventory/v1`:
  classification, source commit, probed engine identity, Cargo.lock/tree and
  generator hashes, and per-file archive hashes. `signature` is null and
  `build_origin_verified` is false. It records a local inventory, not SLSA build
  provenance or a signature by the original builder.
- `cargo-tree.txt` preserves discovery input for audit. It can contain local
  source paths; the SBOM normalizes workspace component paths.

An ambiguous dependency source, changed native input, mismatching executable,
archive/unpacked mismatch or existing output directory fails the operation.
The sidecars do not alter the archive. Authenticating a builder, signing,
hosted provenance and publication remain separate release actions.

## Deployment boundaries

The SDK caller deadline bounds an invocation, not CPU or whole-host memory.
The operational queue/cancellation recipes are in
[native consumer checks](native-consumer-checks.md). Network namespaces and
identity-bound process cleanup do not make trusted HTML a hostile-input sandbox.

Linux [resource limits](https://man7.org/linux/man-pages/man2/getrlimit.2.html)
can be lowered for an ordinary process and inherited by its children. They do
not pool budgets across the tree:

| Limit | Actual scope |
|---|---|
| RLIMIT_CPU | CPU seconds per process; the hard boundary sends SIGKILL. Not a wall deadline or an aggregate CPU quota. |
| RLIMIT_AS | Virtual address space; mmap/brk can fail with ENOMEM. Not an RSS/cgroup memory ceiling. Runtime address-space reservations can exceed resident memory. |
| RLIMIT_FSIZE | Size of each file; SIGXFSZ/EFBIG at the boundary. Not a quota for total retained output. |
| RLIMIT_NPROC | Process/thread count associated with the real UID; not private per-document admission. Privileged users are exempt. |

Do not select limits by treating a successful small fixture as a production
capacity result. Set work/retention quotas and concurrency for the selected
application and retain its typed failures and storage/readback results.
An outer timeout that kills only a process/group does not prove that escaped
descendants are contained. Aggregate CPU/memory/tasks and group-wide termination
need an existing deployment boundary such as an approved service/container.

[systemd resource controls](https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html)
operate on cgroups and have a different scope. The benchmark's reviewed root
broker and delegated service must not be replaced with per-process limits or
ordinary RSS sampling. This toolset neither creates that service nor claims
kernel aggregate limits or a container deployment were validated.
