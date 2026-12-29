# Crabjar Init System Abstraction Layer

**Status:** Implemented  
**Date:** 2026-11-01  
**Scope:** `crabjar` deployment infrastructure, service management

## Context

Crabjar currently deploys services using dinit on Artix Linux. As we explore running crabjar on different platforms (Redox in containers, potentially other OSes), we need to abstract the init system layer so deployment code doesn't hardcode dinit-specific behavior.

This spec defines an abstraction layer that allows crabjar to manage services across different init systems while maintaining a consistent API.

## Problem

Current deployment assumes dinit:
```hemlock
// Current: hardcoded dinit
fn deploy_service(name, config) {
    write_file(`/etc/dinit.d/${name}`, generate_dinit_config(config));
    exec("dinitctl restart " + name);
}
```

This breaks when deploying to:
- Redox (uses its own init)
- Systems with runit or systemd
- Container environments without any init system

## Solution: Init System Abstraction Layer

### API Design

```hemlock
// Abstract service manager interface
trait ServiceManager {
    fn start(name: string): Result;
    fn stop(name: string): Result;
    fn restart(name: string): Result;
    fn status(name: string): ServiceStatus;
    fn enable(name: string): Result;  // Start on boot
    fn disable(name: string): Result;
    fn list(): array<string>;
}

// Factory pattern to select init system at runtime
fn get_service_manager() -> ServiceManager {
    if (detect_dinit()) {
        return DinitManager();
    } else if (detect_runit()) {
        return RunitManager();
    } else if (detect_systemd()) {
        return SystemdManager();
    } else {
        return NullManager();  // No init system (containers)
    }
}
```

### Implementation Plan

**Phase 1: Detection layer**
- Add `crabjar/deploy/src/init_detect.rs`
- Detect available init systems by checking for binaries, config dirs, and running processes
- Return priority-ordered list of detected init systems

**Phase 2: Manager implementations**

Each manager implements the `ServiceManager` trait:

```hemlock
// Dinit manager (current behavior)
struct DinitManager {
    config_dir: string;  // /etc/dinit.d
}

impl ServiceManager for DinitManager {
    fn start(name) {
        exec("dinitctl start " + name);
    }
    // ... other methods
}

// Runit manager
struct RunitManager {
    service_dir: string;  // /etc/sv or /var/service
}

impl ServiceManager for RunitManager {
    fn start(name) {
        let svc = find_service(name);
        if (svc == null) {
            create_runit_service(name, config);
        }
        exec("sv up " + name);
    }
    // ... other methods
}

// Systemd manager
struct SystemdManager {}

impl ServiceManager for SystemdManager {
    fn start(name) {
        exec("systemctl start " + name);
    }
    // ... other methods
}

// Null manager (no init system — manual process management)
struct NullManager {
    processes: map<string, pid>;
}

impl ServiceManager for NullManager {
    fn start(name) {
        let cmd = get_service_command(name);
        let pid = fork_and_exec(cmd);
        self.processes[name] = pid;
    }
    // ... other methods
}
```

**Phase 3: Config file generation**

Each manager generates its own config format:

```hemlock
fn generate_dinit_config(name, config) -> string {
    return `#!/bin/sh
# ${name} service
exec ${config.command} ${config.args}
`;
}

fn generate_runit_service(name, config) {
    let dir = `/etc/sv/${name}`;
    mkdir(dir);
    write_file(`${dir}/run`, generate_run_script(config));
    // ... other runit files
}

fn generate_systemd_unit(name, config) -> string {
    return `[Unit]
Description=${config.description}

[Service]
ExecStart=${config.command} ${config.args}
Restart=on-failure

[Install]
WantedBy=multi-user.target
`;
}
```

### Redox-Specific Considerations

Redox uses its own init system based on `process.spawn()`. The Redox manager would:

```hemlock
struct RedoxManager {
    // Uses Redox's process API directly
}

impl ServiceManager for RedoxManager {
    fn start(name) {
        let config = get_service_config(name);
        let proc = process.spawn(config.command, config.args);
        track_process(name, proc.pid);
    }
    
    fn stop(name) {
        let pid = find_tracked_process(name);
        process.kill(pid);
    }
}
```

### Migration Path

1. **Current state:** All deployment uses dinit directly
2. **Phase 1-2:** Add abstraction layer, wrap existing dinit code in `DinitManager`
3. **Phase 3:** Add other manager implementations as needed
4. **Phase 4:** Update deployment scripts to use `get_service_manager()` instead of hardcoded dinit calls

## Testing Strategy

```hemlock
#[test]
fn test_dinit_manager() {
    let mgr = DinitManager();
    mgr.start("test-service");
    assert(mgr.status("test-service") == Running);
    mgr.stop("test-service");
}

#[test]
fn test_null_manager() {
    let mgr = NullManager();
    mgr.start("echo-hello");
    let status = mgr.status("echo-hello");
    // Service ran and exited
    assert(status == Exited);
}

#[test]
fn test_init_detection() {
    // On Artix with dinit running
    let detected = detect_init_system();
    assert(detected == "dinit");
}
```

## Deliverables

- `crabjar/deploy/src/init_detect.rs` — init system detection
- `crabjar/deploy/src/managers/dinit.rs` — DinitManager implementation
- `crabjar/deploy/src/managers/runit.rs` — RunitManager implementation (optional)
- `crabjar/deploy/src/managers/systemd.rs` — SystemdManager implementation (optional)
- `crabjar/deploy/src/managers/redox.rs` — RedoxManager implementation
- `crabjar/deploy/src/managers/null.rs` — NullManager for containers
- Updated deployment scripts using abstraction layer

## Success Criteria

- Existing dinit deployments continue to work unchanged
- Crabjar can deploy services on systems with different init systems
- Init system is auto-detected at deployment time
- Redox habitat experiment can use the abstraction layer (Phase 3 of that spec)

## Implementation Notes

**Implemented:** 2026-11-01  
**Location:** `/home/crombo/projects/active/crabjar/crabjar-deploy` (new library crate)

### Architecture
- **ServiceManager trait:** Defines the interface for service management operations (start, stop, restart, status, enable, disable, list, deploy, reload)
- **Four manager implementations:** DinitManager, RunitManager, SystemdManager, NullManager
- **Auto-detection:** `detect_init_systems()` probes for dinit (/etc/dinit.d), runit (/etc/sv), and systemd (/run/systemd/system)
- **Factory pattern:** `create_service_manager()` returns the appropriate manager based on detected init system

### Key Design Decisions
- Service configuration uses a structured `ServiceConfig` object with command, args, environment variables, working directory, log file, and restart policy
- Each manager generates its own config format (dinit files, runit scripts, systemd units)
- NullManager provides basic process management for container environments without an init system
- Detection prioritizes dinit > runit > systemd > none

### Testing
14 unit tests covering:
- Manager creation and initialization
- Config generation for each init system (dinit, runit, systemd)
- Init system detection logic
- Factory function behavior

All tests pass. Crate builds cleanly with no warnings.