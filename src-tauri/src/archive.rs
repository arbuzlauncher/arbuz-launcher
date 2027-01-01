//! Bounded read-ahead for ZIP metadata. zip 2 alternates between the central
//! directory and each local header. A single BufReader discards its buffer on
//! every seek. Two small windows let both sequences advance independently.
use std::io::{self, Read, Seek, SeekFrom};

const WINDOW: usize = 16 * 1024;

#[derive(Default)]
struct Window {
    start: u64,
    bytes: Vec<u8>,
}

impl Window {
    fn contains(&self, pos: u64) -> bool {
        pos >= self.start && pos - self.start < self.bytes.len() as u64
    }
}

pub(crate) struct ArchiveReader<R> {
    inner: R,
    pos: u64,
    windows: [Window; 2],
    recent: usize,
}

impl<R> ArchiveReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            pos: 0,
            windows: Default::default(),
            recent: 0,
        }
    }
}

impl<R: Seek> Seek for ArchiveReader<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = match from {
            SeekFrom::Start(pos) => pos,
            SeekFrom::Current(delta) => self
                .pos
                .checked_add_signed(delta)
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
            SeekFrom::End(_) => self.inner.seek(from)?,
        };
        Ok(self.pos)
    }
}

impl<R: Read + Seek> Read for ArchiveReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let index = if let Some(i) = self.windows.iter().position(|w| w.contains(self.pos)) {
            i
        } else {
            self.inner.seek(SeekFrom::Start(self.pos))?;
            if out.len() >= WINDOW {
                let read = self.inner.read(out)?;
                self.pos += read as u64;
                return Ok(read);
            }
            let i = 1 - self.recent;
            let block = &mut self.windows[i];
            block.start = self.pos;
            block.bytes.resize(WINDOW, 0);
            match self.inner.read(&mut block.bytes) {
                Ok(n) => block.bytes.truncate(n),
                Err(e) => {
                    // A retry after a transient I/O error cannot hit stale bytes.
                    block.bytes.clear();
                    return Err(e);
                }
            }
            i
        };
        self.recent = index;
        let window = &self.windows[index];
        let offset = (self.pos - window.start) as usize;
        let n = (&window.bytes[offset..]).read(out)?;
        self.pos += n as u64;
        Ok(n)
    }
}

pub(crate) type Archive = zip::ZipArchive<ArchiveReader<std::fs::File>>;

pub(crate) fn open(path: &std::path::Path) -> zip::result::ZipResult<Archive> {
    Archive::new(ArchiveReader::new(std::fs::File::open(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    struct Counted {
        data: Cursor<Vec<u8>>,
        reads: usize,
        fail_next: bool,
    }

    impl Seek for Counted {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            self.data.seek(from)
        }
    }

    impl Read for Counted {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if std::mem::take(&mut self.fail_next) {
                return Err(io::Error::other("fixture read failure"));
            }
            self.data.read(out)
        }
    }

    #[test]
    fn header_walk_keeps_two_windows_and_recovers_after_a_failed_refill() {
        let bytes: Vec<u8> = (0..5 * WINDOW).map(|i| (i % 251) as u8).collect();
        let mut reader = ArchiveReader::new(Counted {
            data: Cursor::new(bytes.clone()),
            reads: 0,
            fail_next: false,
        });
        let mut header = [0; 31];
        for i in 0..100 {
            for at in [i * 43, 3 * WINDOW + i * 51] {
                reader.seek(SeekFrom::Start(at as u64)).unwrap();
                reader.read_exact(&mut header).unwrap();
                assert_eq!(header, bytes[at..at + header.len()]);
                assert_eq!(
                    reader.stream_position().unwrap(),
                    (at + header.len()) as u64
                );
            }
        }
        assert_eq!(reader.inner.reads, 2);
        reader.inner.fail_next = true;
        reader.seek(SeekFrom::End(-10)).unwrap();
        assert!(reader.read(&mut header).is_err());
        assert_eq!(reader.read(&mut header).unwrap(), 10);
        assert_eq!(header[..10], bytes[bytes.len() - 10..]);
        assert_eq!(reader.read(&mut header).unwrap(), 0);
        reader.rewind().unwrap();
        assert!(reader.seek(SeekFrom::Current(-1)).is_err());
        let mut large = vec![0; 2 * WINDOW];
        reader.read_exact(&mut large).unwrap();
        assert_eq!(large, bytes[..large.len()]);
        reader.seek(SeekFrom::Current(-5)).unwrap();
        reader.read_exact(&mut header).unwrap();
        assert_eq!(
            header,
            bytes[large.len() - 5..large.len() - 5 + header.len()]
        );
    }

    #[test]
    fn zip_entries_and_large_payloads_match_the_source_across_boundaries() {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut data = Vec::new();
        for (i, size) in [WINDOW - 50, 0, 250, WINDOW * 5 + 77, 42]
            .into_iter()
            .enumerate()
        {
            let bytes: Vec<_> = (0..size).map(|n| ((i * 11 + n * 3) % 253) as u8).collect();
            let method = if i % 2 == 0 {
                zip::CompressionMethod::Deflated
            } else {
                zip::CompressionMethod::Stored
            };
            zip.start_file(
                format!("folder/{i}"),
                zip::write::SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
            zip.write_all(&bytes).unwrap();
            data.push(bytes);
        }
        let bytes = zip.finish().unwrap().into_inner();
        let mut archive = zip::ZipArchive::new(ArchiveReader::new(Cursor::new(bytes))).unwrap();
        for i in [3, 0, 2, 4, 1, 3] {
            let mut actual = Vec::new();
            archive
                .by_index(i)
                .unwrap()
                .read_to_end(&mut actual)
                .unwrap();
            assert_eq!(actual, data[i]);
        }
    }
}
