use std::process::Command;
use std::time::Instant;
use unica_process::ProcessLog;

#[cfg(windows)]
pub type WorkspaceChild = super::pending_daemon::PendingWorkspaceService;
#[cfg(not(windows))]
pub type WorkspaceChild = unica_process::ManagedStartupChild;

pub fn spawn_workspace_child(
    command: Command,
    stdout: ProcessLog,
    stderr: ProcessLog,
    startup_deadline: Instant,
) -> Result<WorkspaceChild, String> {
    #[cfg(windows)]
    let spawned = super::pending_daemon::PendingWorkspaceService::spawn(
        &command,
        stdout.into_file(),
        stderr.into_file(),
        startup_deadline,
    );
    #[cfg(not(windows))]
    let spawned = {
        let mut command = command;
        stdout.attach_stdout(&mut command);
        stderr.attach_stderr(&mut command);
        WorkspaceChild::spawn_configured_before(command, startup_deadline)
    };
    spawned.map_err(|err| format!("failed to spawn workspace service: {err}"))
}
