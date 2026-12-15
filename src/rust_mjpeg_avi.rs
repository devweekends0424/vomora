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
    index: Vec<(u32, u32)>,
    failed: bool,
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
    pub fn start(mut out: W, width: u16, height: u16, fps: u32) -> io::Result<Self> {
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
        for n in [1_000_000 / fps, 0, 0, 0x10] {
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
            index: Vec::new(),
            failed: false,
        })
    }

    pub fn write_jpeg(&mut self, jpeg: &[u8]) -> io::Result<()> {
        if self.failed {
            return Err(invalid("recording already failed"));
        }
        if !(4..=MAX_FRAME_BYTES).contains(&jpeg.len())
            || !jpeg.starts_with(&[0xff, 0xd8])
            || !jpeg.ends_with(&[0xff, 0xd9])
        {
            return Err(invalid("expected a bounded, complete JPEG frame"));
        }
        let pos = self.out.stream_position()?;
        let n = jpeg.len() as u64;
        let after_footer = pos + 8 + n + (n % 2) + 8 + 16 * (self.index.len() as u64 + 1);
        if after_footer > MAX_FILE_BYTES || self.index.len() as u32 >= self.max_frames {
            return Err(invalid("recording size or duration limit reached"));
        }
        // If an I/O operation fails after the chunk starts, do not finalize a
        // truncated file. A caller can discard the temporary output.
        self.failed = true;
        self.out.write_all(b"00dc")?;
        u32le(&mut self.out, n as u32)?;
        self.out.write_all(jpeg)?;
        if n % 2 != 0 {
            self.out.write_all(&[0])?;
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
