// Local IPC for this Linux benchmark only. No sockets or network services.
// All FIFOs live in st's existing private per-session temporary directory.
#[cfg(unix)]
mod link {
    use crate::Result;
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub struct Stream {
        input: File,
        output: File,
    }

    impl Read for Stream {
        fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
            self.input.read(data)
        }
    }

    impl Write for Stream {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.output.write(data)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.output.flush()
        }
    }

    fn fifo(path: &Path) -> io::Result<()> {
        if !path.exists() {
            let status = Command::new("/usr/bin/mkfifo")
                .args(["-m", "600", "--"])
                .arg(path)
                .status()?;
            if !status.success() {
                return Err(io::Error::other("mkfifo failed"));
            }
        }
        if !fs::symlink_metadata(path)?.file_type().is_fifo() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(())
    }

    pub fn connect(path: &Path) -> Option<BufReader<Stream>> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // Linux O_NONBLOCK avoids waiting for a daemon that is no longer there.
        let mut inbox = OpenOptions::new().write(true).custom_flags(0o4000).open(path).ok()?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let id = (u64::from(std::process::id()) << 32) | n;
        let request = path.with_extension(format!("{id}.req"));
        let response = path.with_extension(format!("{id}.res"));
        fifo(&request).ok()?;
        fifo(&response).ok()?;
        // A single short write stays atomic if two clients arrive together.
        inbox.write_all(format!("{id}\n").as_bytes()).ok()?;
        let input = File::open(response).ok()?;
        let output = OpenOptions::new().write(true).open(request).ok()?;
        Some(BufReader::new(Stream { input, output }))
    }

    pub fn listen(
        path: &Path,
    ) -> Result<impl FnMut() -> io::Result<BufReader<Stream>> + Send + use<>> {
        fifo(path)?;
        let mut inbox = BufReader::new(OpenOptions::new().read(true).write(true).open(path)?);
        let path = path.to_owned();
        Ok(move || {
            let mut line = String::new();
            inbox.read_line(&mut line)?;
            let id = line.trim().parse::<u64>().map_err(io::Error::other)?;
            let output = OpenOptions::new().write(true)
                .open(path.with_extension(format!("{id}.res")))?;
            let input = File::open(path.with_extension(format!("{id}.req")))?;
            Ok(BufReader::new(Stream { input, output }))
        })
    }
}
