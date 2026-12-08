use std::fs::File;
use std::io::{self, Write};
use std::os::windows::io::AsRawHandle;
use std::ptr;
use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
use windows_sys::Win32::System::Pipes::{
    GetNamedPipeHandleStateW, SetNamedPipeHandleState, PIPE_NOWAIT,
};

/// A pipe attached to standard output with nonblocking writes.
pub struct NonblockingStdoutPipe {
    file: File,
    mode: u32,
}

impl NonblockingStdoutPipe {
    /// Opens the process output pipe, or returns None for other stdout handles.
    pub fn open() -> io::Result<Option<Self>> {
        use std::os::windows::io::AsHandle;
        Self::new(File::from(io::stdout().as_handle().try_clone_to_owned()?))
    }

    fn new(file: File) -> io::Result<Option<Self>> {
        let handle = file.as_raw_handle();
        // SAFETY: file owns the handle and keeps it live for the call.
        if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
            return Ok(None);
        }
        let mut mode = 0;
        // SAFETY: the handle stays live, mode is writable, and all other outputs are optional.
        let result = unsafe {
            GetNamedPipeHandleStateW(
                handle,
                &mut mode,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        set_mode(&file, mode | PIPE_NOWAIT)?;
        Ok(Some(Self { file, mode }))
    }

    /// Writes available bytes and reports WouldBlock when the pipe is full.
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.file.write(bytes) {
            Ok(0) if !bytes.is_empty() => Err(io::ErrorKind::WouldBlock.into()),
            result => result,
        }
    }
}

impl Drop for NonblockingStdoutPipe {
    fn drop(&mut self) {
        let _ = set_mode(&self.file, self.mode);
    }
}

fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    // SAFETY: file owns a live handle and mode stays valid throughout the call.
    let result =
        unsafe { SetNamedPipeHandleState(file.as_raw_handle(), &mode, ptr::null(), ptr::null()) };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
