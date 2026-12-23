//! Bounded, single-track MJPEG AVI muxer for the OBS-free recording prototype.
//! The caller supplies complete JPEGs of the configured size. No media APIs,
//! audio, threads, or network are used here.
use std::io::{self, Seek, SeekFrom, Write};

const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MAX_SECONDS: u32 = 300;

pub struct MjpegAvi<W> {
    out: W,
    riff_size: u64,
    total_frames: u64,
    stream_length: u64,
    movi_size: u64,
    movi_type: u64,
    max_frames: u32,
    max_bytes: u64,
    dimensions: (u16, u16),
    index: Vec<(u32, u32)>,
    failed: bool,
}

/// Input rejections happen before writing a chunk. A failed I/O operation or
/// a terminal recording budget violation bars further writes and publication.
#[derive(Debug)]
pub enum FrameWriteError {
    InvalidJpeg,
    WrongDimensions {
        expected: (u16, u16),
        actual: (u16, u16),
    },
    Limit,
    Io(io::Error),
    Closed,
}

/// Bounded header inspection only: no entropy decode or full JPEG validation.
/// Accept 8-bit baseline, extended sequential, or progressive frame headers.
fn jpeg_dimensions(jpeg: &[u8]) -> Option<(u16, u16)> {
    if !(4..=MAX_FRAME_BYTES).contains(&jpeg.len())
        || !jpeg.starts_with(&[0xff, 0xd8])
        || !jpeg.ends_with(&[0xff, 0xd9])
    {
        return None;
    }
    let mut header = &jpeg[2..jpeg.len() - 2];
    let mut dimensions = None;
    while let Some(mut marker) = header.strip_prefix(&[0xff]) {
        while let Some(rest) = marker.strip_prefix(&[0xff]) {
            marker = rest;
        }
        let (&kind, tail) = marker.split_first()?;
        // Standalone markers, stuffing, and duplicate SOI/EOI are invalid
        // here; this path has not entered entropy-coded scan data.
        if kind < 0xc0 || matches!(kind, 0xd0..=0xd9 | 0xff) {
            return None;
        }
        let length = u16::from_be_bytes(tail.get(..2)?.try_into().ok()?) as usize;
        if length < 2 {
            return None;
        }
        let payload = tail.get(2..length)?;
        match kind {
            0xc0..=0xc2 => {
                let [8, hi, lo, wi, wo, count, components @ ..] = payload else {
                    return None;
                };
                if dimensions.is_some()
                    || *count == 0
                    || components.len() != 3 * usize::from(*count)
                {
                    return None;
                }
                let size = (
                    u16::from_be_bytes([*wi, *wo]),
                    u16::from_be_bytes([*hi, *lo]),
                );
                if size.0 == 0 || size.1 == 0 {
                    return None;
                }
                dimensions = Some(size);
            }
            0xda => {
                let (&count, scan) = payload.split_first()?;
                if count == 0 || scan.len() != 2 * usize::from(count) + 3 {
                    return None;
                }
                // At least one entropy byte before EOI.
                return (tail.len() > length).then_some(dimensions).flatten();
            }
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => return None,
            _ => {}
        }
        header = tail.get(length..)?;
    }
    None
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn u32le(out: &mut impl Write, value: u32) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn u16le(out: &mut impl Write, value: u16) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn patch(out: &mut (impl Write + Seek), at: u64, value: u32) -> io::Result<()> {
    let here = out.stream_position()?;
    out.seek(SeekFrom::Start(at))?;
    u32le(out, value)?;
    out.seek(SeekFrom::Start(here))?;
    Ok(())
}

fn list(out: &mut (impl Write + Seek), kind: &[u8; 4]) -> io::Result<u64> {
    out.write_all(b"LIST")?;
    let size = out.stream_position()?;
    u32le(out, 0)?;
    out.write_all(kind)?;
    Ok(size)
}

fn end_chunk(out: &mut (impl Write + Seek), size_field: u64) -> io::Result<()> {
    let size = out.stream_position()? - size_field - 4;
    patch(out, size_field, size as u32)
}

impl<W: Write + Seek> MjpegAvi<W> {
    pub fn start(out: W, width: u16, height: u16, fps: u32) -> io::Result<Self> {
        Self::start_with_limit(out, width, height, fps, MAX_FILE_BYTES)
    }

    fn start_with_limit(
        mut out: W,
        width: u16,
        height: u16,
        fps: u32,
        max_bytes: u64,
    ) -> io::Result<Self> {
        if width == 0 || height == 0 || width > 4096 || height > 2160 || !(1..=60).contains(&fps) {
            return Err(invalid("unsupported dimensions or frame rate"));
        }
        if out.stream_position()? != 0 || out.seek(SeekFrom::End(0))? != 0 {
            return Err(invalid("recording output must be empty"));
        }
        let w = u32::from(width);
        let h = u32::from(height);
        let max_frames = fps * MAX_SECONDS;

        out.write_all(b"RIFF")?;
        let riff_size = out.stream_position()?;
        u32le(&mut out, 0)?;
        out.write_all(b"AVI ")?;
        let hdrl = list(&mut out, b"hdrl")?;

        out.write_all(b"avih")?;
        u32le(&mut out, 56)?;
        for n in [(1_000_000 + fps / 2) / fps, 0, 0, 0x10] {
            u32le(&mut out, n)?;
        }
        let total_frames = out.stream_position()?;
        for n in [0, 0, 1, 0, w, h, 0, 0, 0, 0] {
            u32le(&mut out, n)?;
        }
        let strl = list(&mut out, b"strl")?;
        out.write_all(b"strh")?;
        u32le(&mut out, 56)?;
        out.write_all(b"vidsMJPG")?;
        for n in [0, 0, 0, 1, fps, 0] {
            u32le(&mut out, n)?;
        }
        let stream_length = out.stream_position()?;
        for n in [0, 0, u32::MAX, 0] {
            u32le(&mut out, n)?;
        }
        for n in [0, 0, width, height] {
            u16le(&mut out, n)?;
        }
        out.write_all(b"strf")?;
        u32le(&mut out, 40)?;
        for n in [40, w, h] {
            u32le(&mut out, n)?;
        }
        u16le(&mut out, 1)?;
        u16le(&mut out, 24)?;
        out.write_all(b"MJPG")?;
        for n in [w * h * 3, 0, 0, 0, 0] {
            u32le(&mut out, n)?;
        }
        end_chunk(&mut out, strl)?;
        end_chunk(&mut out, hdrl)?;
        let movi_size = list(&mut out, b"movi")?;
        let movi_type = movi_size + 4;

        Ok(Self {
            out,
            riff_size,
            total_frames,
            stream_length,
            movi_size,
            movi_type,
            max_frames,
            max_bytes,
            dimensions: (width, height),
            index: Vec::new(),
            failed: false,
        })
    }

    pub fn write_jpeg(&mut self, jpeg: &[u8]) -> Result<(), FrameWriteError> {
        use FrameWriteError::*;
        if self.failed {
            return Err(Closed);
        }
        let actual = jpeg_dimensions(jpeg).ok_or(InvalidJpeg)?;
        if actual != self.dimensions {
            return Err(WrongDimensions {
                expected: self.dimensions,
                actual,
            });
        }
        // From the first I/O operation onward the output may no longer be
        // trustworthy; reset the flag only after the index has the whole chunk.
        self.failed = true;
        let pos = self.out.stream_position().map_err(Io)?;
        let n = jpeg.len() as u64;
        let after_footer =
            pos.checked_add(8 + n + (n % 2) + 8 + 16 * (self.index.len() as u64 + 1));
        if after_footer.is_none_or(|end| end > self.max_bytes)
            || self.index.len() as u32 >= self.max_frames
        {
            return Err(Limit);
        }
        self.out.write_all(b"00dc").map_err(Io)?;
        u32le(&mut self.out, n as u32).map_err(Io)?;
        self.out.write_all(jpeg).map_err(Io)?;
        if n % 2 != 0 {
            self.out.write_all(&[0]).map_err(Io)?;
        }
        self.index.push(((pos - self.movi_type) as u32, n as u32));
        self.failed = false;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        if self.failed || self.index.is_empty() {
            return Err(invalid("cannot finalize an empty or failed recording"));
        }
        end_chunk(&mut self.out, self.movi_size)?;
        self.out.write_all(b"idx1")?;
        u32le(&mut self.out, self.index.len() as u32 * 16)?;
        for (offset, size) in &self.index {
            self.out.write_all(b"00dc")?;
            u32le(&mut self.out, 0x10)?;
            u32le(&mut self.out, *offset)?;
            u32le(&mut self.out, *size)?;
        }
        end_chunk(&mut self.out, self.riff_size)?;
        patch(&mut self.out, self.total_frames, self.index.len() as u32)?;
        patch(&mut self.out, self.stream_length, self.index.len() as u32)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn fixture_jpeg(w: u16, h: u16, odd: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .encode(
                &vec![110; usize::from(w) * usize::from(h)],
                w.into(),
                h.into(),
                image::ExtendedColorType::L8,
            )
            .unwrap();
        if (bytes.len() % 2 != 0) != odd {
            // Valid 5-byte COM segment with 1-byte payload.
            bytes.splice(2..2, [0xff, 0xfe, 0, 3, b'X']);
        }
        bytes
    }

    #[test]
    fn v0582_cap_reserves_riff_pad_and_index_and_bars_publication_on_one_byte_over() {
        let frame = fixture_jpeg(12, 10, true);
        let blank = MjpegAvi::start(Cursor::new(Vec::new()), 12, 10, 5).unwrap();
        let exact = blank.out.position() + 8 + frame.len() as u64 + 1 + 8 + 16;
        for (cap, want_publish) in [(exact + 1, true), (exact, true), (exact - 1, false)] {
            let mut out =
                MjpegAvi::start_with_limit(Cursor::new(Vec::new()), 12, 10, 5, cap).unwrap();
            let written = out.write_jpeg(&frame);
            if !want_publish {
                assert!(matches!(written, Err(FrameWriteError::Limit)));
            } else {
                written.unwrap();
            }
            // Publication is gated on successful finish in the app, too.
            let published = out.finish().ok().map(Cursor::into_inner);
            assert_eq!(published.is_some(), want_publish);
            if let Some(bytes) = published {
                assert_eq!(bytes.len() as u64, exact);
                assert_eq!(u64::from(le(&bytes, 4)) + 8, exact);
                assert_eq!(&bytes[bytes.len() - 24..][..4], b"idx1");
            }
        }
    }

    #[test]
    fn v0583_bad_header_does_not_consume_a_frame_or_poison_next_write() {
        let mut out = MjpegAvi::start(Cursor::new(Vec::new()), 12, 10, 5).unwrap();
        let initial = out.out.position();
        assert!(matches!(
            out.write_jpeg(&[0xff, 0xd8, 0xff, 0xd9]),
            Err(FrameWriteError::InvalidJpeg)
        ));
        assert_eq!(out.out.position(), initial);
        out.write_jpeg(&fixture_jpeg(12, 10, false)).unwrap();
        assert_eq!(out.index.len(), 1);
        assert!(out.finish().is_ok());
    }

    #[test]
    fn v0584_sof_dimensions_reject_swapped_size_and_keep_matching_size() {
        let mut out = MjpegAvi::start(Cursor::new(Vec::new()), 13, 9, 5).unwrap();
        let wrong = fixture_jpeg(9, 13, true);
        let good = fixture_jpeg(13, 9, false);
        assert_eq!(jpeg_dimensions(&wrong), Some((9, 13)));
        let initial = out.out.position();
        assert!(matches!(
            out.write_jpeg(&wrong),
            Err(FrameWriteError::WrongDimensions {
                expected: (13, 9),
                actual: (9, 13)
            })
        ));
        assert_eq!(out.out.position(), initial);
        out.write_jpeg(&good).unwrap();
        assert_eq!(out.index.len(), 1);
        assert!(out.finish().is_ok());
    }

    fn le(bytes: &[u8], pos: usize) -> u32 {
        u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap())
    }

    #[test]
    fn avi_index_points_to_frames_and_excludes_odd_byte_padding() {
        let odd = &fixture_jpeg(1280, 720, true);
        let even = &fixture_jpeg(1280, 720, false);
        let mut avi = MjpegAvi::start(Cursor::new(Vec::new()), 1280, 720, 5).unwrap();
        avi.write_jpeg(odd).unwrap();
        avi.write_jpeg(even).unwrap();
        let bytes = avi.finish().unwrap().into_inner();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(le(&bytes, 4) as usize + 8, bytes.len());
        let main = bytes.windows(4).position(|tag| tag == b"avih").unwrap() + 8;
        assert_eq!(le(&bytes, main + 16), 2);
        assert_eq!(le(&bytes, main + 24), 1);
        assert_eq!(le(&bytes, main + 32), 1280);
        assert_eq!(le(&bytes, main + 36), 720);
        let movi = bytes.windows(4).position(|tag| tag == b"movi").unwrap();
        let index = bytes.windows(4).position(|tag| tag == b"idx1").unwrap();
        assert_eq!(le(&bytes, movi - 4) as usize, index - movi);
        assert_eq!(le(&bytes, index + 4), 32);
        for (i, frame) in [odd, even].iter().enumerate() {
            let entry = index + 8 + i * 16;
            assert_eq!(&bytes[entry..entry + 4], b"00dc");
            assert_eq!(le(&bytes, entry + 12) as usize, frame.len());
            let offset = movi + le(&bytes, entry + 8) as usize;
            assert_eq!(&bytes[offset..offset + 4], b"00dc");
            assert_eq!(le(&bytes, offset + 4) as usize, frame.len());
            assert_eq!(&bytes[offset + 8..offset + 8 + frame.len()], &frame[..]);
            if frame.len() % 2 != 0 {
                assert_eq!(bytes[offset + 8 + frame.len()], 0);
            }
        }
    }

    struct FailAfter {
        dst: Cursor<Vec<u8>>,
        writes_left: Option<usize>,
    }

    impl Write for FailAfter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(writes_left) = &mut self.writes_left {
                if *writes_left == 0 {
                    return Err(io::Error::other("synthetic disk fault"));
                }
                *writes_left -= 1;
            }
            self.dst.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.dst.flush()
        }
    }

    impl Seek for FailAfter {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.dst.seek(pos)
        }
    }

    #[test]
    fn disk_error_mid_frame_poisoned_writer_never_finalizes() {
        let mut avi = MjpegAvi::start(
            FailAfter {
                dst: Cursor::new(Vec::new()),
                writes_left: None,
            },
            1280,
            720,
            5,
        )
        .unwrap();
        let frame = &fixture_jpeg(1280, 720, false);
        avi.write_jpeg(frame).unwrap();
        avi.out.writes_left = Some(2); // tag and length succeed; payload fails.
        let Err(FrameWriteError::Io(fault)) = avi.write_jpeg(frame) else {
            panic!("mid-chunk I/O not classified");
        };
        assert_eq!(fault.kind(), io::ErrorKind::Other);
        avi.out.writes_left = None;
        assert!(matches!(
            avi.write_jpeg(frame),
            Err(FrameWriteError::Closed)
        ));
        assert!(avi.finish().is_err());
    }
}
