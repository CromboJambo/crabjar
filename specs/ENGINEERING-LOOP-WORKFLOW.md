# Engineering Loop Workflow Spec

**Date**: 2026-12-09
**Status**: Proposed
**Inspiration**: Water Flow Path Dependency conversation — the engineering loop section and "don't confuse causal consistency with causal correctness"
**Applies to**: All agent-assisted development in CrabJar, pesti, and related projects

## 1. Executive Summary

The engineering loop is a structured workflow for agent-assisted development that separates **specification responsibility** (human) from **implementation execution** (agent). The core insight: the human doesn't produce every implementation detail, but must maintain responsibility for problem definition and recognize when implementation drifts from intent.

This spec operationalizes the workflow as a living, version-controlled practice with five layers, three optimization targets, and a deviation-reporting mechanism that makes architectural drift visible before it becomes expensive.

### The Central Distinction

> "The important part is that the human doesn't have to manually produce every implementation detail. The human has to maintain responsibility for the problem definition and recognize when the implementation is drifting away from it."

This is not AI-assisted autocomplete. It's a division of labor where:
- **Human**: Owns the specification (goals, invariants, constraints, acceptance criteria)
- **Agent**: Executes within the specification, reports deviations
- **Loop**: Accept, reject, revise, redirect — repeat until implementation satisfies specification

## 2. The Five Layers

The engineering loop operates at five layers of abstraction. Each layer constrains the next, and deviations are detected by comparing actual behavior against the layer above.

### Layer 1: Specification (Human-Owned)

**Artifacts**: Goals, invariants, constraints, acceptance criteria

This is the top of the stack. Everything below must be traceable to something here. The specification is:
- **Living**: Version-controlled, updated as understanding evolves
- **Machine-readable where possible**: Not just prose — structured enough that agents can check conformance
- **The human's responsibility**: The agent can suggest refinements, but the human owns the final definition

**Format** (example for a feature):
```yaml
# specs/features/moe-ffn-support.yaml
goal: "Support MoE FFN layers in Qwen4exp architecture models"
invariants:
  - "All 512 routed experts must be loadable from GGUF"
  - "Shared expert is always active regardless of routing"
  - "Output must match llama.cpp reference within quantization tolerance"
constraints:
  - "CPU implementation first, CUDA optimization later"
  - "Memory usage must not exceed 2x dense FFN equivalent"
acceptance_criteria:
  - "Qwen3.8-Flash-Next GGUF loads without errors"
  - "Forward pass produces finite outputs (no NaN/Inf)"
  - "Output logits comparable to llama.cpp reference (KL divergence < 0.05)"
```

### Layer 2: Architecture (Human + Agent)

**Artifacts**: Types, interfaces, state transitions, dependencies

This layer translates the specification into structural constraints. In Rust terms: type signatures, trait definitions, module boundaries. The agent proposes architecture; the human approves or redirects.

**Key principle**: Type signatures are typed causal chains. `fn process(&mut self)` establishes who owns what and when transitions happen. The architecture layer makes causal assumptions explicit so they can be checked.

**Deviation detection**: Does the implementation introduce types, dependencies, or state transitions not present in the architectural spec? If yes, flag for human review.

### Layer 3: Implementation (Agent-Executed)

**Artifacts**: Ownership, lifetimes, types, error boundaries

The agent writes code within the constraints of Layers 1 and 2. This is where Rust's type system does its work: making invalid states unrepresentable, enforcing ownership at compile time, catching memory safety issues before runtime.

**Key principle**: Causal consistency is established here. The machine behaves within defined structural constraints. But consistency ≠ correctness (see CAUSAL-CORRECTNESS-TESTING-SPEC.md).

**Deviation detection**: Does the implementation violate architectural constraints? New dependencies on unapproved crates? State transitions that bypass the typestate model? Flag for review.

### Layer 4: Verification (Agent + Human)

**Artifacts**: Tests, properties, proofs, behavioral comparisons

This is where causal correctness is established. Not just "does it compile and run?" but "is it computing the right thing?"

**Verification hierarchy**:
1. **Unit tests**: Individual functions produce expected outputs
2. **Integration tests**: Components work together correctly
3. **Property tests**: Invariants hold for all inputs (proptest)
4. **Behavioral comparisons**: Output matches reference implementation (CAUSAL-CORRECTNESS-TESTING-SPEC.md)
5. **Formal proofs** (selective): Lean 4 for properties that warrant it

**Key principle**: "This also gives you a natural place to introduce Lean when a property warrants formal proof, without trying to formally prove every mundane implementation detail." Formal verification is a tool, not a goal. Use it where the property is important and the proof is tractable.

### Layer 5: Evaluation (Human-Owned)

**Artifacts**: Accept, reject, revise specification, redirect

The human evaluates whether the implementation satisfies the specification. This is not a rubber stamp — it's an active comparison of intended behavior against actual behavior.

**Outcomes**:
- **Accept**: Implementation satisfies specification. Merge, document, move on.
- **Reject**: Implementation deviates from specification. Send back with specific feedback.
- **Revise specification**: The specification itself was wrong or incomplete. Update Layer 1, re-run the loop.
- **Redirect**: The approach is fundamentally wrong. Back up to Layer 2 (architecture) or Layer 1 (specification).

**Repeat** until the implementation satisfies the intended specification.

## 3. The Three Optimization Targets

The conversation identified three different things being optimized in agent-assisted development:

| Target | What it measures | Danger if over-optimized |
|--------|------------------|--------------------------|
| **Throughput** | Lines of code generated per unit time | 10,000 lines/hour with architectural drift undetected for days |
| **Consistency** | System behaves predictably within constraints | Causal consistency without causal correctness — runs fine, computes wrong |
| **Correctness** | System computes the right thing | Analysis paralysis — perfect verification of the wrong problem |

> "An agent that generates 10,000 lines in an hour but takes three days to diagnose architectural drift isn't necessarily productive. An agent that produces 200 lines, verifies them, identifies a mistaken assumption, and corrects it in minutes may be much more valuable."

The third target (correctness) is where the intelligence/recovery hypothesis becomes particularly useful: intelligence as "the speed at which a system can recover from discovering that its current trajectory is suboptimal."

**Practical implication**: Optimize for **time-to-discover-wrong-assumption**, not lines-per-hour. A fast agent that catches its own mistakes in minutes beats a faster agent that takes days to realize it's solving the wrong problem.

## 4. Deviation Reporting Mechanism

### 4.1 The Problem

Agents typically report success as "compilation succeeded" or "tests passed." This is a consistency signal, not a correctness signal. Architectural drift — where the implementation gradually diverges from the specification while still compiling and passing tests — goes undetected until it's expensive to fix.

### 4.2 The Solution

Agents report **deviations against the specification**, not just compilation status. Every agent turn should answer:

1. **Conformance**: Does this change conform to the current specification (Layer 1)?
2. **Architectural alignment**: Does this change respect the architectural constraints (Layer 2)?
3. **Verification status**: What verification was performed? What remains unverified?
4. **Deviations**: What assumptions were made that aren't in the specification? Where does the implementation diverge from the spec?

**Format** (agent report template):
```yaml
conformance:
  spec_ref: "specs/features/moe-ffn-support.yaml"
  status: conformant  # conformant | deviated | spec-gap
  notes: "Implementation matches specification for routed experts. Shared expert 
          gating uses sigmoid as specified."
  
architectural_alignment:
  new_types: [MoeFFNLayer]
  new_dependencies: []
  state_transitions_affected: [ModelLoading::load_layer]
  alignment: aligned  # aligned | deviation
  
verification:
  performed:
    - "Unit tests: MoeFFNLayer tensor loading (12 tests)"
    - "Integration test: Qwen3.8-Flash-Next model loads"
  not_performed:
    - "Behavioral comparison against llama.cpp reference (Tier 1, pending)"
  known_gaps:
    - "Router top-k selection not yet validated against reference implementation"

deviations:
  - assumption: "Using Option A (Vec<Linear>) for expert storage instead of Option B 
                (contiguous buffer) as noted in spec §3 Phase 1"
    justification: "Simpler for initial correctness; optimization deferred to Phase 2"
    requires_approval: false
```

### 4.3 Spec-Gap Detection

When the agent encounters a situation not covered by the specification, it must flag it as a **spec-gap** rather than making an unrecorded decision:

```yaml
deviations:
  - type: spec-gap
    description: "Specification doesn't define behavior when n_expert_used > n_expert"
    agent_decision: "Clamp to n_expert with warning log"
    requires_approval: true  # Human must confirm or update spec
```

This makes the specification's completeness visible. Spec-gaps are opportunities to improve Layer 1, not just work around it.

## 5. Living Specification Practice

### 5.1 Version-Controlled Specs

Specifications are not READMEs. They're version-controlled artifacts with:
- **Git history**: Every change to the spec is tracked and attributable
- **Structured format**: YAML/JSON for machine-readable parts, Markdown for narrative
- **Cross-references**: Specs reference each other (e.g., CAUSAL-CORRECTNESS-TESTING-SPEC.md references acceptance criteria in feature specs)
- **Status tracking**: Proposed → Approved → Implemented → Superseded

### 5.2 Spec Update Triggers

The specification should be updated when:
1. **Verification reveals a spec error**: The implementation is correct but the spec was wrong
2. **A spec-gap is resolved**: Human approves an agent's assumption, codifying it in the spec
3. **Architecture changes**: Typestate transitions or module boundaries change
4. **New constraints emerge**: Performance requirements, compatibility needs

**Rule**: If the implementation and specification disagree, one of them is wrong. Determine which, update the other. Never let them drift silently.

### 5.3 Selective Formal Verification

Lean 4 integration points (where properties warrant formal proof):
- **Typestate transition invariants**: Prove that no invalid transitions are possible
- **Attention kernel numerical properties**: Prove absence of Inf/NaN under defined conditions
- **KV cache correctness**: Prove cache invalidation semantics match the specification

**Not** for:
- Routine CRUD operations
- Configuration parsing
- Anything where a well-written test suite provides equivalent confidence at lower cost

## 6. Workflow in Practice

### 6.1 Starting a Feature

```
1. Human writes/updates Layer 1 spec (goal, invariants, constraints, acceptance criteria)
2. Agent proposes Layer 2 architecture (types, interfaces, state transitions)
3. Human reviews and approves/redirects architecture
4. Agent implements (Layer 3) within architectural constraints
5. Agent verifies (Layer 4): tests, properties, behavioral comparisons
6. Agent reports: conformance, alignment, verification status, deviations
7. Human evaluates (Layer 5): accept, reject, revise spec, or redirect
8. Repeat from step 4 until acceptance
```

### 6.2 Handling Drift

When the agent detects architectural drift during implementation:

```
1. STOP: Don't continue implementing on a drifting trajectory
2. DIAGNOSE: Where does the implementation diverge from the spec? Why?
3. CLASSIFY:
   - Spec error → Update Layer 1, continue
   - Implementation error → Fix implementation, continue
   - Architectural insight → Propose Layer 2 change for human approval
4. REPORT: Document the drift, diagnosis, and resolution in the deviation report
5. RESUME: Continue with corrected trajectory
```

This is the intelligence/recovery hypothesis in action: the speed of steps 1-4 determines productivity more than raw implementation speed.

### 6.3 The "Idealized Self" Principle

> "You can identify an idealized version of yourself. You can define the goal, write the specification, and understand the desired outcome. But none of that moves you there. Your actual trajectory is determined by the sequence of environments, decisions, constraints, and corrections that you experience."

Applied to agent-assisted development:
- The **specification** is the idealized destination
- The **implementation trajectory** is the actual path through the maze
- **Corrections** (rejections, spec revisions, redirects) are the turns in the maze
- **Responsibility** includes designing conditions that make better decisions possible (good specs, clear constraints, fast feedback loops)

> "Your idealized self is also a moving target. You need room to discover that the original destination was wrong. Otherwise, you can become very efficient at optimizing toward an outdated goal."

Applied: The specification is allowed to change. A well-structured engineering loop makes spec revision a first-class operation, not a failure mode. If verification consistently reveals that the specification's acceptance criteria are unachievable or misaligned with the actual problem, revise the specification rather than forcing the implementation to conform to a wrong target.

## 7. Success Criteria

1. **Spec coverage**: Every active feature has a Layer 1 spec (goal, invariants, constraints, acceptance criteria)
2. **Deviation reporting**: Agent reports include conformance, alignment, verification status, and deviations (not just "tests passed")
3. **Drift detection time**: Architectural drift is detected within the same development session it occurs (not days later)
4. **Spec update rate**: Specifications are updated when implementation reveals spec errors or gaps (measured by spec git history)
5. **Recovery speed**: Time from discovering a wrong assumption to correcting trajectory is measured and tracked (target: minutes, not days)

## 8. Relationship to Other Specs

| Spec | Relationship |
|------|--------------|
| CAUSAL-CORRECTNESS-TESTING-SPEC.md | Layer 4 verification strategy for pesti |
| TYPESTATE-AGENT-LIFECYCLE-SPEC.md | Layer 2 architecture pattern for CrabJar agent lifecycle |
| RUSTC_ARCHITECTURE_LESSONS.md | Source of architectural patterns (query system, typestate, delegates) |

## 9. References

- Water Flow Path Dependency conversation (ChatGPT, 2026-12-09): Engineering loop section, "don't confuse causal consistency with causal correctness," intelligence/recovery hypothesis
- User's pinned chats: Agent Architecture Evolution, Computing Truth Hypothesis (related conceptual frameworks)
