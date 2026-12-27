---
id: ADR-019-A1
title: Toolchain Bump 1.97.1 → 1.101.0 + candle-core 0.11 (zip vulnerability closure)
status: Draft — BLOCKED PREMISE (see execution findings); toolchain component decoupled as optional hygiene
amends: ADR-019
date: 2026-12-26
see_also: [[ADR-019]], pesti specs/SECURITY-ZIP-VULNS.md
---

# ADR-019-A1: Toolchain Bump to 1.101.0 (Draft)

## Execution Findings (2026-12-26 — premise correction)

Execution of this amendment's plan surfaced a dependency-trace error in its own context section, caught at the step-3 gate before any manifest edit shipped:

**The candle-core 0.11 bump does NOT close the five Dependabot alerts.** `mistralrs-core 0.8.1` — the latest published release — pins candle-nn/candle-core to 0.10.x, keeping zip 7.4.0 in pesti's graph via `pesti-runner → mistralrs-core → candle-nn 0.10 → candle-core 0.10.2 → zip 7.4.0`. Verified empirically: bumping the direct candle deps to 0.11.1 yields *two* coexisting candle versions in `cargo tree` while the vulnerable branch survives — zero security gain.

Consequences for this amendment:
- **Security motivation collapses**: no manifest change available today clears the alerts short of forking mistralrs (rejected) or waiting for an upstream mistralrs release on candle 0.11. Resolution path corrected in pesti `specs/SECURITY-ZIP-VULNS.md` (Option A: track mistralrs; Option B: architectural — drop/replace mistralrs-core).
- **Toolchain component decouples**: the 1.97.1 → 1.101.0 bump remains valid standalone drift hygiene (the pin dates from 2026-07-14; stable is now 1.101.0). Validation data point: pesti workspace `cargo check` under 1.101.0 passed clean (zero errors, routine unused-dep warnings only) with the candle stack still on 0.10.2. Whether to execute it as a standalone hygiene change is a separate decision — it no longer carries security urgency and would entail the full three-repo + nix closure + redeploy cycle described below.
- **Prerequisite relationship preserved for later**: when mistralrs eventually migrates to candle 0.11, the toolchain bump (≥1.100) becomes mandatory in the same change — smallvec 2.x rides along either way. The execution plan below remains the correct mechanics for that day.

**Disposition**: held pending operator decision — (a) execute toolchain bump as standalone hygiene now, (b) hold everything until mistralrs unblocks, or (c) open the architectural conversation about pesti's mistralrs dependency.

**Update 2026-12-27 — operator chose (a); nix closure refresh hit a second blocker.** The toolchain bumps were committed and pushed to all three repos (`4f60053` pesti, `7f8de3e` crabjar, `300d837` riod) after clean 1.101.0 checks. Steps 5–6 (fenix refresh + closure rebuild/redeploy) then failed at the fetch stage: fenix `c29c9fd2` pins `sha256-A1abGIb…` for `channel-rust-1.101.0.toml`, but static.rust-lang.org currently serves content hashing to `sha256-rSLPnWPx…` (verified stable across 8+ fetches; manifest Last-Modified 2026-12-24 — rust-lang regenerated the channel manifest for a version-pinned release two days after its 2026-12-22 debut). The build-time fetch observed yet a third generation (`t1CsQq…`), indicating recent dist-side churn. This is the failure class fenix#265 describes; its resolution ("expected behavior" for rolling channels) does not fully cover version-pinned toolchains whose manifests get regenerated. Fenix main had not moved past `c29c9fd2` as of this writing, and a retry cannot succeed while the pin and served content diverge. **Fleet impact: none** — existing closures (1.97.1-era) keep running; only new closure builds are blocked. A one-shot watch (`~/.hermes/scripts/fenix-1101-watch.sh`, fires ~12h) reports whether the pin converges; if not, the fenix maintainer's own #265 advice — overlay-based toolchain selection instead of `fromToolchainFile` FODs — becomes the primary path (architectural change to both flakes, requires approval).

## Status

**Draft** — proposed, not yet scheduled. Execution follows the plan below when approved; each step is independently verifiable and rollback is per-repo `git revert` (the pin is a file-local decision, exactly as ADR-019 Phase 1 intended).

## Context

ADR-019 Phase 1 pinned `rust-toolchain.toml` to **1.97.1** across crabjar, riod, and pesti on 2026-12-24. Two days later, a GitHub Dependabot triage on pesti (5 alerts: 1 critical, 3 high, 1 medium — all in `zip 7.4.0`) hit the pin head-on:

```
pesti-runner → mistralrs-core 0.8.1 → candle-core 0.10.2 → zip 7.4.0  (vulnerable)
```

The fixes live in `zip` 9.x, which **candle-core 0.11.1** depends on (`zip ^9.1.3`). But candle-core 0.11's tree pulls `smallvec 2.0.0`, which requires **rustc ≥ 1.100** — incompatible with the 1.97.1 pin. The build fails hard at MSRV resolution; there is no partial path (verified: `[patch.crates-io]` version overrides are rejected by cargo for same-registry patches, and zip-rs has no 9.x git tags).

Current stable is **1.101.0** (released 2026-12-22), which satisfies smallvec's MSRV. The installed toolchain (1.97.1) dates from 2026-07-14 — the pin is now ~5 months behind stable, so this bump also retires drift that Phase 1 was never meant to freeze permanently ("Deliberate upgrades only: bump the channel after verifying builds/tests pass" — this is that deliberate upgrade).

Interim posture while this amendment is unscheduled: documented risk in pesti `specs/SECURITY-ZIP-VULNS.md` (supply-chain-only attack surface; trusted model sources). The critical RCE stays open until execution.

## Decision (proposed)

1. **Bump `channel = "1.101.0"`** in `rust-toolchain.toml` for all three repos (crabjar, riod, pesti — fleet-identical by design; fenix `fromToolchainFile` shares the file as single source of truth).
2. **Upgrade pesti candle stack 0.10.2 → 0.11.1** (candle-core/nn/transformers/datasets), closing all five Dependabot alerts in one move.
3. **Refresh fenix hashes** in crabjar + riod flakes (`flake.lock` update — the toolchain file changed), rebuild closures on jambo, redeploy via `nix copy` + `nix profile add`.

## Execution Plan

Ordered; each step gates the next:

1. `rustup toolchain install 1.101.0` on jambo (build node).
2. Bump pins in all three repos; run `cargo check` + test suites per repo under 1.101.0. **pesti first** (highest pressure). Watch for: new clippy lints across the workspace, edition-2024 interactions, and any other MSRV bumps hiding behind smallvec.
3. pesti candle upgrade: `cargo update` after the manifest change; full test suite; then the numerical gate on ftw3 — `test_gemm_layout` must hold **max_diff 0.0** (candle bump touches the bridge path; semver says compatible, measurement says so) plus a `benchmark_tok` sanity run.
4. Push; confirm Dependabot alerts resolve (or dismiss with pointer to `specs/SECURITY-ZIP-VULNS.md` → this amendment).
5. Nix lane: update fenix hashes in crabjar + riod flakes; rebuild `crabjar-worker`, `crabjar-conductor`, `riod` closures on jambo (**serialized** — strata RAM discipline, ADR-019 Phase 2 pitfall 6); smoke from store.
6. Redeploy: `nix copy --to ssh://<alias>` + profile-add per target; restarts follow the labctl never-restart model (pending-restart table, not silent bounces); `labctl drift-fleet` clean afterward.
7. sovnode aarch64 cross-build under the new toolchain (rides the pending Phase 2 increment).

## Risks and Mitigations

| Risk | Likelihood | Mitigation |
|---|---|---|
| New compiler/clippy warnings across three repos | High (cosmetic) | Warnings accepted; debt cleanup is separate work — precedent: riod's clippy debt was explicitly out of Phase 1 scope |
| candle-core 0.10→0.11 API break in pesti bridge | Low (semver) | Test suite + ftw3 GEMM parity gate (step 3) before anything ships |
| CUDA path breakage under new rustc (cudarc 0.19.10 / nvcc 13.x interaction) | Low-Medium | ftw3 validation gate is the blocker for fleet rollout; stock-driver fallback unaffected (pesti builds are per-machine) |
| fenix hash churn breaks nix builds | Medium (expected) | flake.lock is the source of truth; step 5 rebuild verifies before any deploy |
| Unknown MSRV>1.97 crates beyond smallvec in pesti tree | Medium | Step 2's full `cargo check` surfaces them all at once; pin precise versions if any conflict |

**Rollback**: per-repo `git revert` of the toolchain commit (pesti additionally reverts the candle bump + lockfile). Nix closures are content-addressed — previous generations remain in profiles until GC. No fleet state is mutated irreversibly by any step.

## Options Considered

- **Stay on 0.10.2, document risk** (current interim state) — viable short-term; rejected as an end state because the critical RCE stays open indefinitely and a candle-core backport of the zip fix to 0.10.x is unlikely under their semver discipline.
- **Vendor/fork candle-core with zip pinned to 9.x** — rejected: permanent divergence from upstream for one dependency; ADR-019's vendoring stance reserves forks for API-surface pins (riod/guard pattern), not transitive security patches.
- **`[patch.crates-io]` override** — technically impossible: cargo rejects same-registry version patches (must point to a different source), and zip-rs publishes no 9.x git tags. Verified during triage.
- **Bump pesti only, leave crabjar/riod on 1.97.1** — rejected: the fleet-identical toolchain file is deliberate (fenix `fromToolchainFile` shares it); divergence re-introduces exactly the drift ADR-019 exists to kill.
- **Nightly channel** — rejected: stable lane for fleet artifacts; nightly is experiment-lane only (rust-nightly skill territory).

## Success Criteria

- [ ] All five Dependabot alerts resolved or formally dismissed with amendment reference
- [ ] pesti test suite green under 1.101.0 (incl. safetensors regression tests)
- [ ] ftw3 GEMM parity: `test_gemm_layout` max_diff 0.0 post-candle-upgrade
- [ ] crabjar + riod nix closures rebuild green with refreshed fenix hashes; smoke from store
- [ ] Fleet redeploy complete; `labctl drift-fleet` 5/5 clean
- [ ] sovnode aarch64 closure builds under the new toolchain

## References

- pesti `specs/SECURITY-ZIP-VULNS.md` — full triage + interim risk assessment (commit `997b6fa`)
- Dependabot alerts: https://github.com/CromboJambo/pesti/security/dependabot (11, 10, 9, 8, 7)
- ADR-019 Phase 1 execution log — the pin this amendment supersedes
- `hermetic-rust-builds` skill — fenix/crane pitfalls (serialization, GC roots, drv≠output hash)
- candle-core 0.11.1 dependency manifest: `zip ^9.1.3`, `cudarc ^0.19.10` (unchanged CUDA lane)