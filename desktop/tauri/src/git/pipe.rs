use std::{
    io::{self, Read},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;

pub(super) struct GitPipe<T> {
    reader: T,
    stop: Arc<AtomicBool>,
}

#[cfg(unix)]
impl<T: AsFd> GitPipe<T> {
    pub(super) fn new(reader: T, stop: Arc<AtomicBool>) -> io::Result<Self> {
        use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

        let flags = fcntl_getfl(&reader)?;
        fcntl_setfl(&reader, flags | OFlags::NONBLOCK)?;
        Ok(Self { reader, stop })
    }
}

#[cfg(windows)]
impl<T> GitPipe<T> {
    pub(super) fn new(reader: T, stop: Arc<AtomicBool>) -> io::Result<Self> {
        Ok(Self { reader, stop })
    }
}

#[cfg(unix)]
impl<T: Read> Read for GitPipe<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        poll_read(&self.stop, || self.reader.read(buffer))
    }
}

#[cfg(windows)]
impl<T: Read + AsRawHandle> Read for GitPipe<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        use std::ptr::null_mut;
        use windows_sys::Win32::{
            Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED},
            System::Pipes::PeekNamedPipe,
        };

        if buffer.is_empty() {
            return Ok(0);
        }
        poll_read(&self.stop, || {
            let mut available = 0;
            // reader owns the pipe handle. Peek writes only to the provided
            // byte-count pointer and leaves the bytes for this sole reader.
            let result = unsafe {
                PeekNamedPipe(
                    self.reader.as_raw_handle(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut available,
                    null_mut(),
                )
            };
            if result == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error().is_some_and(|code| {
                    matches!(code as u32, ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
                }) {
                    return Ok(0);
                }
                return Err(error);
            }
            if available == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let available = (available as usize).min(buffer.len());
            self.reader.read(&mut buffer[..available])
        })
    }
}

fn poll_read(stop: &AtomicBool, mut read: impl FnMut() -> io::Result<usize>) -> io::Result<usize> {
    while !stop.load(Ordering::Acquire) {
        match read() {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            result => return result,
        }
    }
    Err(io::Error::other("Git output capture stopped."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_capture_releases_a_reader_while_the_writer_is_open() {
        let (reader, _writer) = std::io::pipe().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let mut capture = GitPipe::new(reader, Arc::clone(&stop)).unwrap();
        let (done, outcome) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            done.send(capture.read(&mut [0u8; 1])).unwrap();
        });
        assert!(outcome.recv_timeout(Duration::from_millis(20)).is_err());
        stop.store(true, Ordering::Release);
        assert!(
            outcome
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_err()
        );
        worker.join().unwrap();
    }
}
