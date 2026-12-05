use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::FileTypeExt;

/// A pipe attached to standard output with nonblocking writes.
pub struct NonblockingStdoutPipe {
    file: File,
    flags: libc::c_int,
}

impl NonblockingStdoutPipe {
    /// Opens the process output pipe, or returns None for other stdout handles.
    pub fn open() -> io::Result<Option<Self>> {
        let file = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        if !file.metadata()?.file_type().is_fifo() {
            return Ok(None);
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // A reopened descriptor does not change the launcher's status flags.
            let file = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(format!("/proc/self/fd/{}", file.as_raw_fd()))
                .unwrap_or(file);
            return Self::new(file);
        }
        #[cfg(not(target_os = "linux"))]
        Self::new(file)
    }

    fn new(file: File) -> io::Result<Option<Self>> {
        if !file.metadata()?.file_type().is_fifo() {
            return Ok(None);
        }
        // SAFETY: file owns the descriptor and F_GETFL takes no additional argument.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        if flags == -1 {
            return Err(io::Error::last_os_error());
        }
        set_flags(&file, flags | libc::O_NONBLOCK)?;
        Ok(Some(Self { file, flags }))
    }

    /// Writes available bytes and reports WouldBlock when the pipe is full.
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }
}

impl Drop for NonblockingStdoutPipe {
    fn drop(&mut self) {
        let _ = set_flags(&self.file, self.flags);
    }
}

fn set_flags(file: &File, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: file owns a live descriptor and F_SETFL takes an integer argument.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags) } == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
