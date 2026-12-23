#!/bin/bash
set -e
SK="$HOME/projects/active/crabjar/.agents/skills"
mkdir -p "$(dirname "$SK/test-role-clearer")" && mv "$SK/.archive/test-role-clearer" "$SK/test-role-clearer" && echo restored test-role-clearer
mkdir -p "$(dirname "$SK/snapshot-ref-act")" && mv "$SK/.archive/snapshot-ref-act" "$SK/snapshot-ref-act" && echo restored snapshot-ref-act
mkdir -p "$(dirname "$SK/skill-creator")" && mv "$SK/.archive/skill-creator" "$SK/skill-creator" && echo restored skill-creator
mkdir -p "$(dirname "$SK/session-persistence")" && mv "$SK/.archive/session-persistence" "$SK/session-persistence" && echo restored session-persistence
mkdir -p "$(dirname "$SK/session-backtrace")" && mv "$SK/.archive/session-backtrace" "$SK/session-backtrace" && echo restored session-backtrace
mkdir -p "$(dirname "$SK/rust-nightly")" && mv "$SK/.archive/rust-nightly" "$SK/rust-nightly" && echo restored rust-nightly
mkdir -p "$(dirname "$SK/preamble-manager")" && mv "$SK/.archive/preamble-manager" "$SK/preamble-manager" && echo restored preamble-manager
mkdir -p "$(dirname "$SK/loop-detector")" && mv "$SK/.archive/loop-detector" "$SK/loop-detector" && echo restored loop-detector
mkdir -p "$(dirname "$SK/knowledge-triage")" && mv "$SK/.archive/knowledge-triage" "$SK/knowledge-triage" && echo restored knowledge-triage
mkdir -p "$(dirname "$SK/idle-timeout")" && mv "$SK/.archive/idle-timeout" "$SK/idle-timeout" && echo restored idle-timeout
mkdir -p "$(dirname "$SK/how-foo")" && mv "$SK/.archive/how-foo" "$SK/how-foo" && echo restored how-foo
mkdir -p "$(dirname "$SK/grex")" && mv "$SK/.archive/grex" "$SK/grex" && echo restored grex
mkdir -p "$(dirname "$SK/dotfiles-breach")" && mv "$SK/.archive/dotfiles-breach" "$SK/dotfiles-breach" && echo restored dotfiles-breach
mkdir -p "$(dirname "$SK/domain-allowlist")" && mv "$SK/.archive/domain-allowlist" "$SK/domain-allowlist" && echo restored domain-allowlist
mkdir -p "$(dirname "$SK/create-state-doc")" && mv "$SK/.archive/create-state-doc" "$SK/create-state-doc" && echo restored create-state-doc
mkdir -p "$(dirname "$SK/bounded-agent-execution")" && mv "$SK/.archive/bounded-agent-execution" "$SK/bounded-agent-execution" && echo restored bounded-agent-execution
mkdir -p "$(dirname "$SK/action-policy")" && mv "$SK/.archive/action-policy" "$SK/action-policy" && echo restored action-policy
