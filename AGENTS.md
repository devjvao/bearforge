# Working on Bearforge

Bearforge is a local Go CLI and terminal dashboard for managing shared bare Git repositories and linked worktrees in named workspaces. It invokes the installed Git executable; there is no daemon or database service. GitHub and Bitbucket integrations provide authentication, repository discovery/import, and read-only pull-request observations.

For the Rust and Tauri desktop app, follow the [desktop development guidelines](desktop/AGENTS.md).

## Commands and prerequisites

Run development commands from this checkout's root. Use **Go 1.27.4** (`go.mod`) and **Git 2.40+** on PATH. CI reads its Go version from `go.mod`; the production release toolchain requirement must stay aligned with it.

| Task | Command |
| --- | --- |
| Source build, POSIX | `go build -trimpath -o bin/bearforge ./cmd/bearforge` |
| Source build, Windows | `go build -trimpath -o bin/bearforge.exe ./cmd/bearforge` |
| Inspect version/help | Invoke the built executable with `version`, `version --json`, or `--help` |
| Full tests, Windows CI timeout | `go test -timeout=30m ./...` |
| Full tests, Linux/macOS CI timeout | `go test -timeout=10m ./...` |
| Static checks | `go vet ./...` |
| CI build check | `go build ./cmd/bearforge` |
| Race tests, with cgo/compiler available | `go test -race ./...` |
| Opt-in 60-repository lifecycle test, POSIX | `BEARFORGE_SCALE_TEST=1 go test ./internal/app -run TestPhase2Scale60 -count=1 -timeout=12m` |

In PowerShell, set `$env:BEARFORGE_SCALE_TEST = '1'` before running the scale test's `go test` command. Full tests launch many native Git processes and can exceed Go's default ten-minute package timeout on Windows. The scale test is skipped unless explicitly enabled.

For targeted iteration, test the changed package and its adapters before running the full suite. Tests are ordinary Go `*_test.go` files; there is no Makefile-based build or repository-wide lint configuration. Historical progress records mention optional tooling, but `.github/workflows/ci.yml` is the current required-check reference. Use Go formatting and the surrounding import grouping (standard library, external packages where present, internal packages).

Build into ignored `bin/` rather than leaving the executable at the checkout root. `.tmp/`, `.cache/`, and `dist/` are also ignored. Do not confuse a development build with a verified production release.

### Native-platform constraints

- CI runs tests/vet/build natively on Linux, macOS, and Windows; race tests run on Linux with `CGO_ENABLED=1`. Cross-compilation does not validate filesystem, credential-store, terminal, or process-control behavior.
- Windows race tests require a compatible MinGW-w64 compiler and `libsynchronization.a`; see `docs/development/README.md` rather than assuming enabling cgo alone is sufficient.
- Saved authentication uses Windows Credential Manager, Linux Secret Service, or macOS Keychain. Linux needs a session bus and an unlocked collection. macOS needs cgo, Apple clang, and the SDK for native Keychain support; a non-cgo macOS build only retains environment-token workflows.

## Architecture and change locations

The actual startup path is `cmd/bearforge/main.go` -> `internal/cli.Run` -> Cobra command -> `app.Service` -> side-effect adapters. Main installs signal cancellation; **CLI code performs dependency wiring**, notably `options.perform` in `internal/cli/root.go` and the dashboard adapter in `internal/cli/dashboard.go`.

| Area | Responsibility and useful entry points |
| --- | --- |
| `internal/domain` | Intent/value types, observed Git state, portable validation, credential contracts, typed error codes. Uses standard-library dependencies. |
| `internal/app` | Presentation-independent use cases. `service.go` owns consumer interfaces, result/event types, and service dependencies. Workflow-specific files implement planning, execution, verification, and recovery. |
| `internal/cli` | Cobra commands, root discovery, authentication wiring, confirmations, structured/human rendering, dashboard-to-service adapters. |
| `internal/tui` | Bubble Tea v2 models/commands/messages, Bubbles components, Lip Gloss views, bounded operation progress and dashboard readers. Do not put durable workflow policy here. |
| `internal/config` | Strict versioned YAML intent, revision checks, atomic replacement, safe paths and directory identity, root discovery. Does not inspect Git metadata. |
| `internal/operation` | JSON journals, mutation lock, validation and pending-operation enumeration. Implements `app.Journal`. |
| `internal/gitcli` | Git command boundary, transport configuration, live worktree/ref inspection, checked mutations and history preservation. Keep Git subprocess policy here rather than issuing ad hoc commands in app/UI code. |
| `internal/process` | Arbitrary child-command execution, bounded output capture, shell adapters, cancellation and OS-specific descendant/terminal control. Separate from Git orchestration. |
| `internal/auth` | User-scoped connection/grant metadata and native secret storage, credential resolution and authorization scopes. |
| `internal/discovery`, `internal/pullrequests` | Provider dispatch and application-facing discovery/PR integration. `discovery/safety` centralizes installation, clone URL, and pagination validation. |
| `internal/github`, `internal/bitbucket` | Provider HTTP clients, repository listing, PR lookup, in-memory observations, host gates and cooldowns. Bitbucket supports Cloud and Server/Data Center. |
| `internal/release`, `internal/buildinfo`, `cmd/release` | Reproducible packaging/verification and version metadata; not normal runtime workflow code. |

Application interfaces live with their consumers, not in a generic shared ports package. Optional capability interfaces permit richer Git/dashboard adapters without forcing every test double to implement every extension. Keep Cobra, Charm presentation types, YAML decoding, and provider HTTP details out of `app` and `domain`.

### Authority and storage

- YAML defines repository identity, workspace membership, intended branch/base/tracking, and folders. It does not prove what is currently checked out. Git and filesystem observations determine actual refs, worktree registrations, dirty files, and drift. Provider observations never authorize a local mutation.
- Root discovery walks the **physical** current directory and ancestors for the nearest real `.bearforge` directory, even if no catalog exists yet. If absent, the invocation directory is the root. An invalid marker (file, link, reparse point, or inspection error) is an error, not a reason to search above it. See `internal/config/directory.go`.
- Root selection is by working directory, not an assumed `~/code` default. Relative local `repo add` sources resolve from the invocation directory. Help/version/completion must work without opening a store or creating state.
- Intent lives in `.bearforge/catalog.yaml` and `.bearforge/workspaces/<name>.yaml`; operation journals are under `.bearforge/state/operations/`. Managed bare repositories live at `repos/<folder>.git`, and linked checkouts at `<workspace>/<folder>` beneath the selected root. Retirement retains bare storage under `.bearforge/trash/<operation-id>/`.
- Repository IDs, storage folders, workspace IDs, and Git branch names are distinct. Folder omissions in older records resolve to repository IDs; explicit folders are a portable leaf or `parent/leaf`. Use domain folder/path helpers instead of deriving paths directly from IDs. Bitbucket Data Center imports can default to project/slug folders.
- `config.Store` uses strict YAML DTOs, a 2 MiB document limit, content-hash revisions, and validated immutable catalog snapshots. Saves compare expected revisions and use platform-specific replacement. Preserve unknown supported extension data and compatibility behavior rather than editing YAML with string substitution.

## Safety invariants for workflow changes

These are functional requirements exercised by regression tests, not optional cleanup conventions.

1. **Preview without local mutation.** Dry runs must not create even the managed root. Filesystem ref-format probes belong to journal-owned execution, never preview. Preview is not necessarily offline: workspace-update review reads remote advertisements but does not fetch missing objects.
2. **Lock, journal, apply, verify.** Resumable workflows take the root mutation lock and persist intent before Git effects. Unfinished operations block unrelated mutations. Revalidate reviewed plans against current intent revisions and Git state; confirmation is not permission to apply a stale plan. Batch workspace fast-forwards take the lock but use a fresh review after interruption, not journal replay. Their in-memory row digests and targets are not included in serialized preview output.
3. **Partial success is durable.** Work across repositories is not atomic. Retain completed steps and distinguish a branch that advanced before a later checkout failure (`domain.AdvancedBranchError`) from a mutation that never happened. Recovery verifies existing effects instead of blindly replaying; arbitrary child commands are never automatically rerun.
4. **Refuse unsafe paths.** `Store.SafePath` rejects traversal and existing symlinks/reparse points. Preserve OS-specific identity/lifecycle checks around replacement, rename and removal. Do not bypass them with unchecked joins or recursive deletion.
5. **Preserve user work and history.** Removal and missing-worktree recovery consider untracked/ignored files, private refs/history, Git registrations, and unmanaged linked worktrees. Do not replace those checks with only `Status.Dirty()` or prune/reset to make tests pass. Follow existing removal/recovery workflows.
6. **Do not assume the files ref backend.** Case-distinct refs, case-insensitive filesystems, and reftable are handled explicitly in `gitcli/ref_storage.go` and related files. Existing linked worktrees are not automatically migrated. Shallow/promisor history must not silently become proof of ancestry or trigger lazy network work during local inspection.
7. **Use the controlled Git boundary.** `gitcli.Client` strips inherited repository/config override variables, disables prompts/pagers/optional locks, uses timeouts, bounds output, and sanitizes diagnostics. Its offline mode blocks transport and lazy fetch. Preserve those properties when adding commands.

Local filesystems are the supported root storage. Network/cloud-synced mutable roots, manual relocation, automatic adoption of existing clones/worktrees, custom remote-helper protocols, and submodule provisioning are unsupported; do not silently introduce them as recovery shortcuts.

## CLI and dashboard contracts

- Preserve `app.Result`, `app.Item`, and typed `domain.Error` codes. Results carry `schema_version: 1`; success results initialize `results` to an empty slice rather than null. CLI error handling maps safety refusals to exit 3, invalid input to 2, unavailable dependencies to 4, cancellation to 130, and other domain failures to 1.
- `--json` / `--output=json` emits one result. JSONL emits monotonically sequenced progress/output records followed by a `type: result` record. Keep unstructured diagnostics and progress out of machine-readable stdout; preserve stdout/stderr routing for human child output. Human output has several specialized renderers, not one universal table.
- Interactive presentation requires human output, terminal stdin/stdout/stderr, input enabled, nonquiet mode, no `CI`, and `TERM` other than `dumb`. Tests using buffers exercise noninteractive behavior; `--yes` does not make streams interactive.
- Status inspection runs bounded workers, publishes completed rows serially to its callback, and returns deterministic repository-ID order. Cancellation stops queued work and joins active workers. Do not serialize all observation just to simplify UI updates or make completion order determine final ordering.
- Dashboard refreshes carry request IDs and cancellation contexts. Ignore stale completions after refresh/workspace changes. Incremental updates carry completed rows; the final snapshot reconciles authoritative results. Register workers before spawning/waiting and drain them on shutdown.
- Operation progress buffering is bounded/coalesced so slow rendering cannot block journal finalization. Dashboard read streams use cancellation-aware backpressure. Keep these distinct lifecycles intact. CLI callbacks serialize writer access and JSONL sequencing; dashboard mutation adapters copy the service before assigning per-operation `Observe` callbacks.
- In `internal/process`, a normal nonzero child exit is recorded in `ProcessResult.ExitCode`, not returned as a Go error. Output callbacks may run concurrently and receive data beyond the bounded capture. Windows `.cmd`/`.bat` execution requires explicit shell mode.

## Provider and credential boundaries

- Local status/dashboard refresh is distinct from explicit fetch, import, and PR network actions. Provider observations are timestamped in-memory snapshots, not persisted Git facts. Reuse provider clients so shared per-authority gates, caches, and rate-limit cooldowns remain effective; refresh bypasses cached success, not cooldown.
- Provider API authentication and Git transport authentication are separate. Do not put tokens in catalog/workspace YAML, journals, URLs, errors, or process arguments. Opaque credentials redact formatting and reject serialization; use the resolver/authorization methods.
- Saved connection/grant metadata is user-scoped (`bearforge/auth/connections.json` under the OS configuration directory); secrets live in native stores with no plaintext fallback. Publication failure can leave either registry generation live, so secret cleanup must preserve all potentially referenced secrets. Follow existing replacement and pending-cleanup protocols.
- Automatic `GH_TOKEN`/`GITHUB_TOKEN` and `BITBUCKET_TOKEN` selection is restricted to canonical public installations. Custom APIs require an explicit token environment selection or saved scoped resolver; missing explicit credentials fail closed rather than falling back.
- Redirects, pagination, clone URLs, API authority, ports and installation context paths are security boundaries. Preserve checks before transmission, bounded page/body handling, complete-result validation, and credential/grant-aware cache keys. Provider errors must not expose secrets or unsafe redirect targets.
- Provider spelling is not uniform: auth normalizes public Bitbucket as `bitbucket-cloud`, while discovery dispatch uses `bitbucket`. Use existing normalization/matching helpers instead of equating raw strings across layers.
- The saved-login flow is token-only. OAuth application setup, browser authorization, and refresh are not implemented workflows; guided login opens token setup pages instead.

## Testing practices and useful references

- Application/Git integration tests use real disposable local repositories and worktrees, not company credentials. Start with `internal/app/integration_test.go` and nearby workflow-specific regression files. Fixtures resolve temporary-directory symlinks (important on macOS), isolate Git config, and disable detached maintenance to avoid snapshot races.
- CLI tests invoke `cli.Run` with injected streams, temporary working directories and environment overrides; assert exit codes, structured output, refusals, and absence of unexpected state. Preserve no-write assertions for failed review/dry run.
- Provider tests use `httptest` TLS servers and injected transports with request counters. Test that forbidden redirects/pagination never reach another origin, not merely that an error is returned. Auth tests inject secret stores and publication failures instead of requiring live system credentials.
- TUI tests drive models/messages/commands with fake sources and synchronization channels. Relevant coverage includes stale results, bounded progress, shutdown draining, Unicode/control sanitization, and small-terminal layouts. Platform terminal/process tests have OS-specific files; shell tests skip unavailable shells.
- Performance reports under `docs/development/*-performance.md` contain executable benchmark/fixture recipes for status, Git child-process counts, dashboard refresh, journals, catalog saves, imports, sync, and PR lookup. Consult the relevant report before changing concurrency/caching. Large real-Git fixtures and dashboard writer captures are opt-in; offline terminal replay uses Python with `pyte==0.8.2`.

## Documentation and releases

Use `docs/onboarding.md` and current command help for implemented user behavior, `docs/dashboard.md` for dashboard interactions, and `docs/development/README.md` for platform/build/test details. The architecture blueprint and `docs/superpowers/` specs/plans include future capabilities and historical snapshots; verify against current source before implementing or documenting them. In particular, the blueprint's startup/composition description is not a substitute for inspecting CLI wiring.

Release work belongs in `docs/releases.md` and `.github/workflows/release.yml`. `cmd/release` builds artifacts only; it does not tag, push or publish. It requires a new/empty output directory and refuses overwrites. All default targets include Darwin, requiring a native macOS host with Apple clang/SDK. For local Linux/Windows smoke snapshots, the documented commands are:

```sh
go run ./cmd/release --snapshot --version v0.2.0-snapshot --out .tmp/release-one --targets windows/amd64,linux/amd64
go run ./cmd/release --snapshot --version v0.2.0-snapshot --out .tmp/release-two --targets windows/amd64,linux/amd64
```

Compare their checksums for reproducibility. Production builds require clean tagged source and the exact pinned toolchain; the workflow runs reusable CI, signs checksums and publishes verified copies with SBOMs/provenance. Publishing a tag is a maintainer action, not an ordinary development check. The currently documented `v0.2.0` tag predates the canonical module path, so do not assume `go install ...@latest` exercises this checkout.
