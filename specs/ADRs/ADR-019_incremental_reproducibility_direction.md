---
id: ADR-019
title: Incremental Reproducibility Direction (hermetic builds, not an overhaul)
status: Accepted
date: 2026-12-24
see_also: [[ADR-002]]
---

# ADR-019: Incremental Reproducibility Direction (hermetic builds, not an overhaul)

## Status

**Accepted** — the direction is pinned; execution is incremental. Each phase ships only when it delivers standalone value. No phase is a prerequisite for starting work on the fleet; no phase authorizes a big-bang migration.

## Context

The fleet builds and deploys Rust artifacts (crabjar, riod, pesti) via `scp` + hand-written dinit units. A 2026-12-24 audit found these reproducibility gaps:

1. **pesti has no tracked Cargo.lock** — every build resolves dependencies fresh; the most performance-critical repo has zero dependency pinning (crabjar and riod do track theirs).
2. **No `rust-toolchain.toml` anywhere** — nightly/stable drift is live risk (a rust-nightly toolchain management skill exists precisely because of this).
3. **Binaries deploy without version metadata** — the conductor cannot tell which build runs where on ftw3/jambo; rollback relies on manual DB/binary backups.
4. **Floating image tags** — supervisor sandboxes pull `rust:slim` by tag; the sandbox environment changes silently under pinned task specs.
5. **Per-machine config drift** — dinit units, riod service profiles, and policy files are hand-maintained across machines; operational lessons accumulate in skills because the manifest doesn't render them.

Two candidate directions were on the table: **Nix + flakes**, and **Redox OS container images** (redoxer — pulled on ftw3 2026-10-31, never run: zero containers, zero units).

## Decision

Adopt an **incremental reproducibility roadmap** in three phases, executed in order as capacity allows:

### Phase 1 — Hygiene (hours of work, no new tooling)

- `rust-toolchain.toml` in crabjar, riod, pesti
- Track Cargo.lock for pesti
- Pin supervisor sandbox images by digest instead of tag
- Version-stamp binaries (git SHA + build date via `build.rs`), report in supervisor heartbeat

### Phase 2 — Hermetic builds (Nix flakes + crane)

- Per-repo (or one fleet) flake providing `nix develop` shells
- `crane` builds pinned to Cargo.lock; nixpkgs input pinned by hash in the flake
- aarch64 cross-builds for sovnode through the same pipeline
- Runs user-mode alongside Artix — the goal is reproducible **artifacts**, not a reproducible OS

### Phase 3 — Declarative config

- labctl renders dinit units + riod service profiles/policies from `lab.toml`
- `labctl apply <machine>` replaces hand-editing `/etc/dinit.d` and `/etc/riod`

### Redox stance (explicit anti-goal)

Redox/redoxer is an **experiment lane only — never a deployment substrate**. It stays available for Rust-first OS exploration, but no fleet reproducibility work depends on it.

### Phase 1 execution log (2026-12-24)

Completed in-repo same day:

- `rust-toolchain.toml` pinning **1.97.1** in crabjar, riod, pesti
- pesti Cargo.lock un-ignored + committed (verified consistent with manifests via `cargo metadata --locked`)
- `build.rs` stamps (git SHA + dirty marker + UTC build date) in crabjar-worker, crabjar-conductor, and riod; supervisor heartbeat health blob now carries `git_sha`/`build_date` (conductor persists it verbatim — no schema change); conductor and riod log the stamp at startup
- default sandbox image digest-pinned: `alpine:3.20@sha256:d9e853e8…`

Deferred by design (incremental, not blocked):

- **Stamped-binary redeployment**: ftw3 supervisor runs the new worker same-day; conductor (jambo/ftw3) and riod (fleet) pick up stamps at their next natural restart cycle — no control-plane or inference downtime spent on a log line.
- **Digest refresh cadence**: pinned image needs deliberate bumps after verifying updates (see Ongoing concerns).
- riod's pre-existing clippy debt (35 warnings, untouched by Phase 1) is separate cleanup, not gated on this ADR.

## Options Considered

- **Status quo** — rejected: the pesti lockfile gap and toolchain drift are active risks, not theoretical ones. Doing nothing means every deploy is a fresh roll of the dependency dice.
- **Nix everywhere (system-level / NixOS migration)** — rejected: the fleet is Arch/Artix with dinit; artifact reproducibility does not require OS reproducibility. Migration cost is enormous and buys nothing Phase 1–2 don't cover. User-mode Nix on Artix is a feature here, not a compromise.
- **Redox images for containers ("max Rust env, crates as first-class package manager")** — rejected as substrate:
  - redoxer runs Redox *userspace applications* (built against `redox_syscall`/`redox_libc`), not arbitrary cargo projects; crabjar/riod/pesti would need porting, and the ports still wouldn't run on the Linux fleet.
  - Redox's package manager is **pkgtools** (source ports from Redox's own repo) — crates.io is not first-class there; this option inverts the stated goal.
  - The stack has hard Linux kernel dependencies: riod writes cgroup v2 files directly, pesti targets CUDA/Vulkan, supervisors need podman/namespaces/dinit/Tailscale. None exist in Redox userspace.
  - The dormant redoxer image on ftw3 (pulled Oct 31, never used) predates and corroborates this assessment.
- **Bazel/rules_rust** — deferred: graph-level hermeticity is powerful but heavyweight for a three-repo fleet; revisit only if crane proves insufficient.
- **"Crates as first-class package manager" without Nix** — partially satisfied by Phase 1 alone (lockfiles + toolchain pins + digest-pinned images). Crane in Phase 2 makes the Cargo.lock graph the actual unit of reproducibility, which is what the phrase really wants.

## Consequences

### Positive consequences

- Every phase ships standalone value; nothing waits for a finished pipeline.
- Phase 1 closes the active risks (unpinned deps, drifting toolchains, unversioned deploys) within days.
- Crane + flakes give reproducible cross-builds (sovnode aarch64) without touching the host OS.
- labctl-rendered config turns the drift lessons in operational skills into manifest truth.
- The Redox question is settled and parked — no recurring re-litigation, experiment lane preserved.

### Negative consequences (trade-offs)

- Two build systems coexist during Phase 2 (cargo for dev iteration, crane/flake for reproducible artifacts). Accepted: dev velocity stays on cargo; hermeticity lives in the flake.
- Nix adds a tool to learn and maintain (flake inputs need periodic updates). Accepted: pinned-by-hash means drift is visible, not silent.
- Version stamping requires a `build.rs` per repo and heartbeat schema additions. Minor.

### Ongoing concerns

- Revisit if the fleet grows past ~5 repos or if Phase 2 cross-builds hit nixpkgs friction on Artix.
- Digest-pinned images need a refresh cadence (security patches) — assign to Phase 1 follow-up, not forever-frozen tags.
- If Redox ever ships a real Linux-container story (it doesn't today), re-evaluate the experiment lane only — the substrate rejection stands on kernel-API grounds, not fashion.

## References

- Nygard, M. (2011). *Documenting Architecture Decisions*. https://www.infoq.com/articles/Architecture-Decision-Lang
- `specs/ADRs/ADR_TEMPLATE.md` — ADR process and conventions for this project
- 2026-12-24 fleet audit: pesti lockfile absence, toolchain drift evidence (git ls-files across crabjar/riod/pesti; ftw3 podman image list)
- `dinit-service-files` + `riod-development` skills — the per-machine drift lessons Phase 3 exists to eliminate

---

## Phase 2 Log — Nix Flakes + Crane Hermetic Builds (2026-12-24)

### Shipped

- **Nix on jambo**: single-user install 2.36.1, store bind-mounted `/home/nix` → `/nix` (fstab-persisted; the 1.8T data volume, not root), flakes enabled, `max-jobs = 2`.
- **crabjar flake**: fenix `fromToolchainFile` serves the exact toolchain from `rust-toolchain.toml` (1.97.1 — one source of truth shared with the rustup dev flow); crane `buildDepsOnly` + `buildPackage` per binary (`crabjar-worker`, `crabjar-conductor`) with `-p` selection; `doCheck = false` for artifact production; devShell with git + zlib `LD_LIBRARY_PATH` hook.
- **riod flake**: same pattern (identical toolchain hash — same toolchain file).
- Source = flake `self` (nix's git-tracked copy), not a worktree filter and not `cleanCargoSource` — see pitfall 1.

### Verified

| Artifact | Store path | Smoke test |
|---|---|---|
| crabjar-worker 0.14.1 | `/nix/store/ddkm59l73rysb81nvr91r8a0bnwbkf11-crabjar-worker-0.14.1` | `--version` + `--help` run from store; nix-openssl RUNPATH resolves at runtime |
| crabjar-conductor 0.14.1 | `/nix/store/74w86riswpk65az1xvwg4ng5ij9qkpam-crabjar-conductor-0.14.1` | Startup stamp `version="0.14.1" git_sha="unknown" build_date="<nix ts>"` — `unknown` by design (no `.git` in sandbox; flake.lock is the identity) |
| riod 0.1.1 | `/nix/store/9cprpfqyc5q5vla7icb3fr8pvd9w4bgj-riod-0.1.1` | All three bins present; `riod --version` runs from store (vendored guard snapshot — see below) |

Reproducibility: every input pinned by narHash in `flake.lock`; content-addressed store ⇒ identical lock → identical output paths. All three artifacts built green from a clean lock on 2026-12-24.

### Pitfalls discovered (all fixed or documented)

1. **`cleanCargoSource` drops data files** — crane's cleaner whitelists cargo-relevant files; `include_str!` targets (`crates/guard/src/schema.sql`, pesti-structural `*.peg`) vanished from the sandbox copy while existing on disk (cargo never noticed). Fix: `src = self` — nix's git-tracked copy includes tracked data files and structurally excludes gitignored secrets vaults / state DBs / 125G `target/`. A naive worktree filter would have copied the secrets vault into the store.
2. **fenix rustc needs libz in devShells** — prebuilt rustc links `libz.so.1` by bare SONAME; build sandboxes resolve it via stdenv, shells don't → explicit `LD_LIBRARY_PATH` export of `pkgs.zlib.out/lib`.
3. **openssl-sys sandbox gap** — needs `nativeBuildInputs = [pkg-config]` + `buildInputs = [openssl]` in commonArgs (OpenSSL 3.5.9 pulled from cache.nixos.org as binaries). rusqlite `bundled` compiles sqlite from source fine (cc available; no system sqlite needed).
4. **crane runs tests during builds** — `buildPackage` checks by default; sandbox has no CA store → 4 env-dependent probe tests failed ("No CA certificates were loaded"; 47/51 passed). Fix: `doCheck = false` on artifact builds, kept out of commonArgs so the deps derivation stays cached across flake edits. Future `checks` attribute should add `pkgs.cacert`.
5. **Workspace selection** — `cargoBuildExtraArgs = "-p <crate>"` required on both `buildDepsOnly` and `buildPackage`.
6. **Serialize nix builds on jambo** — 62Gi RAM, strata resident ~42GB; ~7Gi available during builds; the OOM killer targets strata (inference) first.

### Resolved: riod cross-repo git dep (option 3 — vendored snapshot, 2026-12-24)

riod depended on `crabjar-guard` via `git = "https://github.com/CromboJambo/crabjar.git", branch = "main"` (locked at `ce401d7a`) — a moving-branch dep on an unpublished crate. Local cargo resolved it (`cargo check --locked` ✓), GitHub was in sync, and guard existed at that rev — but **crane's `vendor-cargo-deps` symlinks git-dep packages into a separate `cargo-git-…` store path whose reference dangles inside the build sandbox** → "no matching package named `crabjar-guard` found". Native `cargo vendor` copies real files and works; this was a crane git-dep vendoring defect, not a lockfile problem.

**Fix shipped (option 3)**: guard vendored into riod as a dated snapshot path dep — `vendor/crabjar-guard` (source rev `8863a55`, standalone manifest with versions pinned to crabjar's workspace at snapshot time, edition 2024 preserved; provenance + sync rules in `VENDORED.md`; runtime `guard.db` and crabjar-internal `AGENTS.md` excluded from the copy). The snapshot does not cascade: guard has no crabjar-internal deps, and riod's trust surface is small (`PolicyChain`, `TrustResolver::new/resolve`, `RequestedTrust::working`, `TrustResolution.effective.{layer, confidence, allows_auto_execute}`).

Verified: cargo 91 + 8 tests green (API-compatible across the rev gap — snapshot at HEAD vs old lock at `ce401d7a`), zero `git+https` entries left in the lock, **nix build green** (`riod-0.1.1`, all three bins smoke-tested from store).

Options rejected: (2) `[patch]` via crabjar flake input — two resolution paths (cargo vs nix) is the drift this ADR exists to kill, plus untested `--locked` interaction. Option 1 (custom vendor derivation fighting crane's symlink behavior) — unnecessary once the dep graph stopped needing git vendoring.

**Future upgrade path**: when the fleet Gitea runs a cargo registry (currently `not-running` per lab.toml), publish guard there and depend on it by version — then delete the vendored copy. Sync discipline until then: re-copy + bump the rev in `VENDORED.md` when riod needs guard API changes; drift is compile-time visible because riod pins its API surface.

## Phase 3 Log — Declarative Config (Increment 1: render, 2026-12-24)

### Shipped

- **Schema**: per-machine deployment specs in lab.toml — `[machines.<name>.units.<unit>]` (command / boot / depends_on / logfile / restart / kind / comment) + `[machines.<name>.riod_services.<svc>]` (purpose / resources / binary / args). Parsed by labctl (`render.rs`), not home-lab-core: the v2 converter ignores unknown keys, so the canonical manifest and every existing command are untouched.
- **`labctl render <machine> [--out DIR]`**: pure manifest→artifacts renderer — dinit units (fleet syntax rules encoded: single-line command validation, no `description` key, aligned columns, trailing newline) + riod service profiles (TOML, with the ttl/3 ≥ dormant_timeout warning). Deterministic: same manifest → same bytes, which makes `apply` idempotent and rendered-vs-live diffs meaningful. Refuses non-dinit machines (sovnode is systemd — separate renderer, not implemented).
- **ftw3 backfill**: 3 units (riod daemon, strata-ftw3, llama-server-ftw3-cpu) + 2 riod profiles captured from live state. The inventory sections' `managed_by`/`description` prose stays as documentation; the structured specs are the rendering source of truth.

### Verified

- **Zero-drift proof**: rendered ftw3 artifacts vs live `/etc/dinit.d/*` + `/etc/riod/services/*.toml` — semantic diff (key=value multiset for units, TOML parse for profiles): **5/5 MATCH**. Files hand-maintained through several incidents reproduce exactly from structured manifest data.
- 4 unit tests (fleet-syntax golden, multiline-command rejection, profile TOML round-trip, spec parsing); `labctl validate` regression clean with the new sections present.

### Next increments

1. `labctl apply <machine>` — SSH deploy: sudo-install pattern, `dinit-check` before start, boot.d symlinks from `boot.d.txt`, stop→reload→start cycle for changed units (reload is mandatory for command-line changes), logfile parent dirs created.
2. Drift check as a labctl feature (`render --diff-live`): SSH read + semantic compare — rolecall/triage can consume it.
3. Backfill remaining dinit machines (jambo conductor/kev-9b/orchestrator units; lappy/artix-box wrappers); policies.toml rendering once policy bodies land in the manifest (`[riod.policies.*]` currently carries names only).

### Increment 2: first live apply — jambo riod + chitin-session (2026-12-24)

First real `render → install` cycle (increment 1 was render-only against captured state). jambo gets its first riod deployment: hermetic nix build 0.1.1 replacing a stale Nov-13 binary (prior `/etc/riod` artifacts were flint-era leftovers), dinit units `riod` + `chitin-session`, riod profile purpose=`rendering` + matching `rendering-anytime` policy, setpriv wrapper chain mirroring ftw3, linger enabled for the Wayland socket parent at boot.

Verified: ledger shows `intent_granted` (policy rendering-anytime, risk low) → `allocation_granted` gpus=[1] ram=512 ttl=900; drift diff rendered-vs-live **3/3 MATCH**; chitin-ctl + web console (tailscale serve :9443 → loopback :8090, JWT) exercise the control path under dinit. The render loop's output installed cleanly on a second machine with zero hand-edits — the schema carried the deployment knowledge end to end.

### Increment 3: fleet backfill complete — lappy, artix-box, ftw3 remainder (2026-12-24)

All dinit machines now carry deployment specs in lab.toml. Live capture → render → drift proof: **21/21 MATCH** across lappy (4 units + 1 profile), artix-box (5 units + 4 profiles), ftw3 (5 units + 2 profiles). Findings encoded:

- **Separator normalization**: live units mix `depends-on:` colon syntax with `=`; dinit accepts both (dinit-check clean on lappy/artix-box). Drift comparison normalizes separators; rendered output uses `=`.
- **`run-as` support** added to UnitSpec (artix-box homeassistant/cloudflared run as root).
- **cloudflared drift**: artix-box's CF tunnel (HA external access via ha.crombo.dev) was running + boot-linked but UNDECLARED — an invisible dependency, now captured with profile.
- **Faithful-capture rule**: `smooth_recovery = false` wherever the live unit carries no directive (renderer defaults to true); lappy/artix profiles keep ttl_secs=604800 despite the dormant-timeout advisory — reproduce first, improve later.
- Unlinked units documented as boot=false (lappy hermes-gateway/lappy-worker): parity without behavior change. sovnode remains systemd — renderer explicitly out of scope, separate lane.

### Increment 4: systemd lane — sovnode (2026-12-24)

The "separate renderer" is no longer separate in spirit: `labctl render` now dispatches on `init = "systemd"` and renders `.service`/`.timer` files + drop-ins + an `enable.txt` artifact (mirroring `boot.d.txt`). sovnode backfilled from live capture: **29/29 MATCH/OK** across 15 rendered artifacts (directive-level INI multiset compare) plus bidirectional enablement cross-checks against `systemctl is-enabled`.

Design points that carried over from the dinit lane's lessons:
- **Fidelity over improvement**: optional directives are emitted only when set; `wanted_by = none` reproduces static units' missing `[Install]`; legacy disabled units are captured with `enable = false` rather than deleted.
- **Drop-ins are first-class**: cadvisor's tailnet bind lives in a `.service.d/` fragment that overrides ExecStart — rendering the main file alone would have silently dropped the 2026-11-15 rebind.
- **Scope boundaries**: package units (pacman-owned `/usr/lib`) and podman-generated quadlet outputs are declared but not rendered — regeneration artifacts don't belong in a hand-authored manifest.
- **Bonus finding**: sovnode runs a properly systemd-managed `hermes-gateway.service` (EnvironmentFile + run-as-user) — the reference implementation for fixing jambo's gateway drift (no unit) and lappy's unlinked dinit unit.

Phase 3 backfill is now fleet-complete: every machine with an init system has its deployment specs in lab.toml, render-proven against live state.

### Increment 5: `labctl apply` v1 — systemd install path (2026-12-24)

The first command that touches targets. Scope v1: systemd machines only — unit files, drop-ins, timers; riod profiles and dinit installation are not included (the dinit-lane apply from "next increments" item 1 remains future work).

Safety model:
- **Semantic comparison**: INI multiset of (section, key, value) — header comments and formatting never count as drift. Comments are preserved on update (only the directive lines within changed sections are rewritten).
- **Enable-only reconciliation**: declared-enabled but not live → enable; live-enabled but declared-disabled → report only (auto-disable could stop something deliberate).
- **Never restarts**: changed units that are running are reported for manual restart — a deploy command must not silently bounce services.
- Staging via `/run` + sudo-install pattern, `daemon-reload` after changes, confirmation gate unless `--yes`; `--dry-run` prints the plan without touching the target.

Target resolution: operator ssh alias first (encodes the verified access path — user, port, identity file; sovnode = root@…:8822), manifest-derived `user@ip` as fallback; first reachable candidate wins, failures reported together.

Dogfooded on sovnode: dry-run and real run both correctly no-op (15 artifacts MATCH, exit 0, zero writes) — render's determinism promise now holds through the install path.

### Increment 6: dinit apply lane + `labctl drift` (2026-12-24)

apply now dispatches on `init`. The dinit lane installs units to `/etc/dinit.d`, riod profiles to `/etc/riod/services` (compared as parsed TOML — key order and formatting never count as drift), reconciles boot.d symlinks (enable-only; extra live links are report-only), creates logfile parent directories, and validates with `dinit-check` — on failure every installed file is rolled back from `/run` backups. Same safety model as the systemd lane: semantic comparison, enable-only reconciliation, never restarts.

`labctl drift <machine>` is the new read-only command (no sudo needed): classifies every declared artifact plus enablement/boot state against live, prints per-artifact status, exits 1 when drift is found — consumable by rolecall/triage as a health check. This productizes the ad-hoc capture scripts that proved increments 1–4.

Fleet verification: `drift` clean on all five machines (ftw3 7 artifacts, jambo 7, artix-box 9, lappy 5, sovnode 15) — the Rust semantic comparison reproduces the Python drift proofs fleet-wide. 23 unit tests; development caught two real bugs the tests earned their keep on: dinit separator precedence (first `=`/`:` in the line wins, so values may contain the other) and TOML table membership (keys after a `[table]` header belong to that table — reordering across headers changes meaning).

### Increment 7: `labctl drift-fleet` (2026-12-24)

Fleet sweep: every machine with deployment specs checked in parallel (`thread::scope`; each worker reloads the manifest itself — trivial cost, no shared-borrow gymnastics), results aggregated in manifest order. Exit codes are scriptable: 0 = all clean, 1 = drift found, 2 = unreachable machines only (liveness stays rolecall/triage's job). The check core (`check_machine` → `DriftReport`) is shared by single-machine `drift` and the sweep; `classify_all` no longer prints.

Verified: real sweep 5/5 clean in ~5s wall / 1s user (parallelism confirmed); detection path proven with a doctored manifest copy — ftw3's strata-ftw3 command altered in the copy → exactly that artifact flagged, exit 1, live state untouched. Cron-able as `labctl drift-fleet || alert`.

### Increment 8: policies.toml rendering (2026-12-24)

`[riod.policies.<machine>]` previously held only policy *names* — nothing parsed them, and they had already drifted out of accuracy (ftw3 declared `inference-always`, which never existed live). Each section now carries the machine's full `/etc/riod/policies.toml` as a verbatim `body = '''...'''` capture; `body` is required — a declared policy file without one would be dead config again. Render writes it verbatim; drift and apply compare parsed TOML (`Kind::RiodPolicies` → `toml_equal`), so comments and formatting never count as drift.

Scope: only ftw3 (4 policies) and jambo (3) have a live policies.toml; artix-box/lappy run the riod daemon without a policy file, sovnode has no riod.

Verified: rendered output byte-identical to the live captures on both machines; drift and apply dry-run report `policies.toml match`; fleet sweep 5/5 clean (ftw3/jambo now 8 artifacts each). 24 unit tests.

---

## Phase 2 Increment — Fleet Distribution (2026-12-25)

Phase 2 extended beyond jambo: every fleet machine can now *receive* hermetic artifacts; jambo remains the sole build node (RAM discipline against resident strata).

### Shipped

- **User-mode nix 2.36.1 on ftw3, lappy, artix-box (x86_64) + sovnode (aarch64)** — official hash-verified binary tarball, `--no-daemon --yes` single-user install, `/nix` pre-created and chowned to crombo, nix.conf = flakes + `max-jobs = 2`. sovnode via root@:8822 + `sudo -u crombo` (tailnet SSH requires interactive Tailscale auth; direct crombo@:22 unreachable).
- **Distribution path**: `nix copy --to ssh://<alias>` from jambo. ssh-config aliases and custom ports resolve — system ssh does the connecting. Per-target PATH fix: symlink `nix` + `nix-store` from `~/.nix-profile/bin` into `/usr/local/bin`, because non-interactive shells never source `.bashrc` on Arch/Artix.
- **GC durability**: nix 2.36 removed `nix-store --add-root` ("no operation specified"); roots are profile generations — `nix profile add <store-path>`, after which the closure's binaries appear in the profile `bin/`. Applied to every landed closure.

### Verified

| Artifact | Closure | Landed on | Root | Smoke from store |
|---|---|---|---|---|
| crabjar-worker 0.14.1 | 7 paths / 52 MiB NAR | ftw3 | ✓ profile | `--version` → 0.14.1 |
| crabjar-conductor 0.14.1 | 7 paths / 60 MiB NAR | ftw3 | ✓ profile | startup stamp `version="0.14.1" git_sha="unknown"` (by design — no .git in sandbox) |
| riod 0.1.1 | 7 paths / 59 MiB NAR | ftw3, lappy, artix-box | ✓ profile ×3 | `--version` → riod 0.1.1 on each |

Mechanism proven on all four targets with a copy → readback → delete cycle (test closures cleaned up afterward). sovnode: nix installed + copy path verified; artifact rollout awaits aarch64 closures.

### Pitfalls (encoded in the hermetic-rust-builds skill)

1. **drv hash ≠ output hash** — build-log lines show `<hash>-pkg.drv`; stripping `.drv` yields a *different, invalid* store path. Always take the output from `readlink -f result` or `nix path-info .#pkg`.
2. **`nix build` results are not roots** — the 2026-12-24 artifacts were eaten by the 392G→510M GC session because nothing registered them; hence this increment's rebuilds. Profile-add what you keep, or copy out before any GC.
3. **Copied closures are unrooted on the target by default** — profile-add before treating a landed path as durable.

### Scope boundary

Store landing ≠ service cutover. Running dinit units still point at cargo-built binaries (real git SHA stamps); switching unit commands to store paths is a deliberate follow-up under the Phase 3 apply lane (never-restart model).

### Next increments

1. **sovnode aarch64 cross-build** (deferred from Phase 2: dep tree verified cross-clean — no aws-lc-rs, ring only; needs fenix target extension + cross-cc wiring), then artifact rollout to sovnode.
2. **`/nix` subvol separation on targets** — jambo's @nix pattern (snapshot exclusion, GC independence) as per-machine hygiene follow-up.
3. **Service cutover via labctl apply** — unit command → store path, per-machine decision.

---

## Phase 2 Increment — Fleet Hygiene & Service Cutover (2026-12-25)

Follow-up to the fleet-distribution increment: `/nix` subvol separation + first service cutover through the render/apply lane. sovnode (systemd lane) awaits its aarch64 build; everything else landed and drift-clean.

### Lane 2 — /nix subvol separation (btrfs targets)

- **ftw3, lappy, artix-box**: `/nix` migrated from a plain directory on `@` to a dedicated `@nix` sibling subvolume (top-level mount → create → swap → fstab → copy → verify). Mounts are fstab-persistent (`subvol=/@nix,defaults,compress=zstd:1`, mirroring jambo's pattern); verified with `findmnt --verify` (no errors/warnings) and post-migration nix queries (store intact, profile bins resolve).
- **sovnode**: ext4 root — not applicable; documented skip.
- Old store copies kept as `/nix.old` (~520–540 MiB per machine) as a safety net; deletable after a confidence period.
- Migration script guards: quiescence checks (no cwd/exe under /nix, no nix processes), abort-before-destructive ordering, fstab rollback on mount failure.

### Lane 3 — service cutover (dinit machines)

**Convention**: unit commands point at `/home/crombo/.nix-profile/bin/<bin>` (profile path) rather than immutable store paths — stable across rebuilds (no manifest churn on version bumps), atomic generation flip on redeploy, and every affected service runs as root or crombo so home traversal is a non-issue. Redeploy flow: `nix copy` + `nix profile add` + `dinitctl reload/restart`.

**Applied** (labctl apply — never-restart model: files installed, services untouched):

| Machine | Units installed | Restart pending |
|---|---|---|
| jambo | riod, node-exporter† | riod, node-exporter |
| ftw3 | riod, crabjar-supervisor‡ | riod, crabjar-supervisor |
| lappy | riod, lappy-worker§ | riod, lappy-worker (on-demand) |
| artix-box | riod | riod |

† node-exporter: renderer defaults (smooth-recovery + logfile) upgrade jambo's minimal live unit to the fleet template; `/var/log/dinit` verified present.
‡ supervisor unit edits need `dinitctl reload crabjar-supervisor` + restart (cached definition).
§ lappy-worker is boot=false — cutover takes effect whenever it is next started on demand.

Post-apply: **drift-fleet 5/5 clean** (artix-box 19, ftw3 13, jambo 9, lappy 10, sovnode 15 artifacts). Services keep running their cargo-built binaries until reboot or manual reload+restart.

### Manifest corrections found en route (home-lab lab.toml)

1. **Orphaned artix-box riod unit**: `command`/`boot`/`depends_on` keys with no table header — silently polluting lappy's `aur-rebuild-cron` section and leaving artix-box's live riod unit undeclared to render/drift/apply. Header restored; unit declared + cut over.
2. **Stale jambo services.riod**: claimed "NOT deployed / do not probe" — contradicted increment 2's same-day deployment and `[riod].deployed_machines`. Corrected to running; socket path aligned with the live unit.
3. **lappy hermes-gateway backfill**: live re-instrumented 2026-12-25 17:18 during the A2A mesh rejoin — new direct-binary unit (`/usr/bin/hermes gateway run`, run-as crombo, boot-linked) superseding the Dec-24 deliberate-unlink (stale wrapper). Manifest backfilled from live; a blind apply would have unlinked a working mesh node at next boot.
4. **riod service-profile backfills** (on-target tuning, faithful-to-live): artix-box `llama-server-artix` (ram_mb 3072→6144, +ctx-size 65536 / yarn rope / alias) and lappy `llama-server-lappy` (+ctx-size 65536). Both edited on-target 2026-12-25; the manifest now owns the values.

### Pending — sovnode (systemd lane)

Native aarch64 `crabjar-worker` build running on sovnode (Pi5, max-jobs 4); a watcher notifies on completion → root + smoke → then native riod build. Correction to increment 8's scope note: **riod IS running on sovnode** (active systemd unit, Nov-11 binary, `/run/riod.sock` live) — the "sovnode has no riod" claim referred only to policy files. Once both closures land: cut over `systemd_units.crabjar-worker` + `systemd_units.riod` to profile paths via render/apply.

### Post-reboot verification (2026-12-25 evening)

jambo/ftw3/lappy/artix-box rebooted to activate the cutover. Results:

- **Cutover confirmed live**: riod runs from `/nix/store/7mg3xjz2…-riod-0.1.1` on jambo, ftw3, artix-box; ftw3's supervisor worker runs from `/nix/store/f6sjbk8j…-crabjar-worker-0.14.1` with heartbeat established to the jambo conductor (`models=2 podman=true`).
- **Rolecall**: 5/6 machines present, 25/25 services up (artix-box 9/9, ftw3 4/4, jambo 8/8, sovnode 4/4, pixel9a present). lappy absent — see below.
- **jambo node-exporter boot race (fixed)**: the rendered unit's `logfile` directive made dinit open `/var/log/dinit/node-exporter.log` before the `@log` subvol was mounted → "could not be launched" at boot. The minimal live unit had no logfile; every fleet-template equivalent carries `depends-on = network.target`, which empirically lands after fstab mounts on this fleet (riod writes its ledger under /var/log and starts fine). Dependency added, re-applied; running instance started manually (port 9100 OK).
- **ftw3 supervisor conductor-readiness race (recovered; hardening proposed)**: the worker exits 1 when no conductor accepts its initial heartbeat — at boot both conductors were still starting. Manual restart after conductors came up succeeded. smooth-recovery did not self-heal across the window. Hardening options: a `wait-for-conductor.sh` wrapper following the `wait-for-riod.sh` idiom (gates on TCP readiness, not just depends-on ordering), and/or worker-side retry/backoff instead of exit(1) — the latter is the true root fix in crabjar.
- **lappy**: unreachable post-reboot (no LAN ARP response + tailnet timeout). No WoL MAC in manifest. History note (fleet-port-map.md): complete outbound TCP failure over WiFi previously resolved by moving to Ethernet; root cause unconfirmed (WiFi driver/firmware). Physical check needed: powered off / stuck boot / emergency shell / network-dead. If an emergency shell reports a `/nix` mount failure (unlikely — ftw3/artix-box booted fine with identical fstab patterns), comment the `/nix` line, reboot, and fix remotely afterward.