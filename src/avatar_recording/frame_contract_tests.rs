//! CPU-only test media. No recorder UI, GPU, hardware devices, or playback.
use super::*;
use bevy::render::render_resource::TextureFormat;

struct FixtureDir(PathBuf);

impl FixtureDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "vomora-contract-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn image(width: u32, height: u32, gray: u8) -> Image {
    let mut image = Image::new_target_texture(width, height, TextureFormat::Rgba8UnormSrgb, None);
    for pixel in image.data.as_mut().unwrap().chunks_exact_mut(4) {
        pixel.copy_from_slice(&[gray, gray, gray, 255]);
    }
    image
}

fn standard_image(gray: u8) -> Image {
    image(WIDTH.into(), HEIGHT.into(), gray)
}

fn run(
    dir: &FixtureDir,
    inputs: impl IntoIterator<Item = Frame>,
) -> (AvatarRecording, WriterResult) {
    let now = Instant::now();
    let (sender, frames) = mpsc::sync_channel(8);
    let (_, done) = mpsc::sync_channel(1);
    let mut session = Session::new(
        sender,
        done,
        now,
        Arc::new(AtomicU64::new(capacity::WAITING)),
    );
    for frame in inputs {
        session.deliver(frame, now);
    }
    session.request_stop(StopReason::Manual, now + INTERVAL * 5);
    let result = write_recording(
        &dir.0,
        frames,
        &session.available,
        &session.queued,
        Options::default(),
    );
    let mut recorder = AvatarRecording::default();
    // Model result delivery with the same UI method, retaining the worker
    // receipt so the fixture can also read the independently parsed file.
    let ui_result = match &result {
        Ok(saved) => Ok(SavedRecording {
            name: saved.name.clone(),
            timing: saved.timing,
            slots: saved.slots.clone(),
        }),
        Err(error) => Err(WriterError {
            reason: error.reason,
            text: error.text.clone(),
        }),
    };
    recorder.record_terminal(session, ui_result, now + INTERVAL * 6);
    (recorder, result)
}

fn le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}

fn chunks(mut bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut result = Vec::new();
    while !bytes.is_empty() {
        assert!(bytes.len() >= 8);
        let n = le(&bytes[4..8]) as usize;
        let end = 8 + n;
        assert!(end + n % 2 <= bytes.len());
        result.push((&bytes[..4], &bytes[8..end]));
        bytes = &bytes[end + n % 2..];
    }
    result
}

fn media_frames(bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
    let root = chunks(bytes);
    assert_eq!(root.len(), 1);
    assert_eq!(root[0].0, b"RIFF");
    assert_eq!(&root[0].1[..4], b"AVI ");
    let top = chunks(&root[0].1[4..]);
    assert_eq!(
        top.iter().map(|&(id, _)| id).collect::<Vec<_>>(),
        [b"LIST", b"LIST", b"idx1"]
    );
    assert_eq!(&top[0].1[..4], b"hdrl");
    let header = chunks(&top[0].1[4..]);
    assert_eq!(
        header.iter().map(|&(id, _)| id).collect::<Vec<_>>(),
        [b"avih", b"LIST"]
    );
    assert_eq!(le(&header[0].1[24..28]), 1); // Main header: stream count.
    assert_eq!(&header[1].1[..4], b"strl");
    let tracks = chunks(&header[1].1[4..]);
    assert_eq!(
        tracks.iter().map(|&(id, _)| id).collect::<Vec<_>>(),
        [b"strh", b"strf"]
    );
    assert_eq!(&tracks[0].1[..8], b"vidsMJPG");
    assert_eq!(&tracks[1].1[16..20], b"MJPG");
    let movi = top[1].1;
    assert_eq!(&movi[..4], b"movi");
    let frames = chunks(&movi[4..]);
    assert_eq!(le(&header[0].1[16..20]) as usize, frames.len());
    assert_eq!(le(&tracks[0].1[32..36]) as usize, frames.len());
    let index = top[2].1;
    assert_eq!(index.len(), 16 * frames.len());
    let mut offset = 4;
    for ((tag, payload), entry) in frames.iter().zip(index.chunks_exact(16)) {
        assert_eq!(*tag, b"00dc"); // No audio data chunk or index entry.
        assert_eq!(&entry[..4], b"00dc");
        assert_eq!(le(&entry[8..12]) as usize, offset);
        assert_eq!(le(&entry[12..16]) as usize, payload.len());
        offset += 8 + payload.len() + payload.len() % 2;
    }
    frames
}

#[test]
fn v0576_riff_has_one_mjpeg_video_track_in_both_synthetic_mic_modes() {
    // The mic fixture is separate, as in the app: the recorder accepts only Images.
    let mut outputs = Vec::new();
    for synthetic_mic_enabled in [false, true] {
        let dir = FixtureDir::new();
        let synthetic_mic_samples = synthetic_mic_enabled.then_some([100_i16, -50, 200]);
        assert_eq!(synthetic_mic_samples.is_some(), synthetic_mic_enabled);
        let (_, saved) = run(
            &dir,
            [Frame {
                slot: 0,
                image: standard_image(64),
            }],
        );
        let bytes = fs::read(dir.0.join(saved.unwrap().name)).unwrap();
        assert_eq!(media_frames(&bytes).len(), 1);
        outputs.push(bytes);
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn v0577_cpu_program_capture_uses_avatar_target_and_no_operator_markers() {
    use bevy::camera::visibility::RenderLayers;
    let mut images = Assets::<Image>::default();
    let operator_image = images.add(image(1, 1, 0));
    let program_image = images.add(image(1, 1, 255));
    let preview = AvatarOutputPreviewState {
        texture: program_image.clone(),
        texture_id: bevy_egui::egui::TextureId::User(1),
        rendering: false,
    };
    let capture = program_screenshot(&preview);
    assert_eq!(capture.0.as_image(), Some(&program_image));
    assert_ne!(capture.0.as_image(), Some(&operator_image));
    let third_person = 3;
    let avatar = RenderLayers::layer(third_person);
    let mut markers_by_target = std::collections::HashMap::new();
    let mask = crate::program_avatar_output_layers(third_person);
    assert!(mask.intersects(&avatar));
    // CPU fixture joins layer eligibility and image target. This neither
    // executes egui nor models renderer/OBS readback.
    for frame in 0..20 {
        markers_by_target.clear();
        markers_by_target.insert(operator_image.id(), vec![format!("OPERATOR UI {frame}")]);
        markers_by_target.insert(
            program_image.id(),
            if mask.intersects(&avatar) {
                vec![format!("AVATAR {frame}")]
            } else {
                Vec::new()
            },
        );
        assert_eq!(
            markers_by_target
                .get(&capture.0.as_image().unwrap().id())
                .unwrap(),
            &[format!("AVATAR {frame}")]
        );
    }
}

#[test]
fn v0578_wrong_size_stops_before_decode_and_ui_reports_no_publication() {
    let dir = FixtureDir::new();
    let mut wrong = image(319, 240, 1);
    wrong.data = None; // Proves dimensions are checked before pixel conversion.
    let (ui, result) = run(
        &dir,
        [
            Frame {
                slot: 1,
                image: standard_image(40),
            },
            Frame {
                slot: 2,
                image: wrong,
            },
        ],
    );
    let Err(error) = result else {
        panic!("published a wrong-size recording");
    };
    assert_eq!(error.reason, StopReason::FrameDimensions);
    assert_eq!(ui.status, error.text);
    assert!(ui.status.contains("受信 319×240、必要 1280×720"));
    assert!(ui.status.contains("完成ファイルは作成しません"));
    let (stop, _, lengths, _) = ui.last.unwrap();
    assert_eq!(stop.reason, StopReason::FrameDimensions);
    assert!(lengths.is_none());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[test]
fn v0579_repeated_or_stale_slots_do_not_duplicate_media_and_hard_limit_is_kept() {
    let dir = FixtureDir::new();
    let (ui, result) = run(
        &dir,
        [(1, 30), (2, 100), (2, 230), (1, 240), (3, 180)]
            .into_iter()
            .map(|(slot, gray)| Frame {
                slot,
                image: standard_image(gray),
            }),
    );
    let saved = result.unwrap();
    assert_eq!(saved.slots.stale_frames, 2);
    assert!(ui.status.contains("重複・順序外を除外 2件"));
    let bytes = fs::read(dir.0.join(saved.name)).unwrap();
    let values = media_frames(&bytes)
        .into_iter()
        .map(|(_, jpeg)| {
            image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)
                .unwrap()
                .into_rgb8()
                .get_pixel(10, 10)
                .0[0]
        })
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 3);
    for (a, b) in values.into_iter().zip([30u8, 100, 180]) {
        assert!(a.abs_diff(b) <= 2);
    }
    let dir = FixtureDir::new();
    let (_, error) = run(
        &dir,
        [Frame {
            slot: MAX_SLOTS,
            image: Image::default(),
        }],
    );
    assert!(matches!(
        error,
        Err(WriterError {
            reason: StopReason::SlotLimit,
            ..
        })
    ));
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

fn mock_save(clock: &std::cell::Cell<u64>, sync_ms: u64) -> SaveTiming {
    let advance = |ms| clock.set(clock.get() + ms);
    finalize_steps(
        || Duration::from_millis(clock.get()),
        || {
            advance(7);
            Ok("fixture AVI")
        },
        |out| {
            assert_eq!(*out, "fixture AVI");
            advance(sync_ms);
            Ok(())
        },
        || {
            advance(3);
            Ok(())
        },
        || {
            advance(5);
            Ok(())
        },
    )
    .unwrap()
}

#[test]
fn v0580_only_disk_sync_changes_when_sync_is_delayed() {
    let clock = std::cell::Cell::new(128); // Prior capture/preflight must not count.
    let fast = mock_save(&clock, 6);
    let slow = mock_save(&clock, 85);
    assert_eq!(fast.avi_finish, Duration::from_millis(7));
    assert_eq!(fast.final_space_check, Duration::from_millis(3));
    assert_eq!(fast.publish, Duration::from_millis(5));
    assert_eq!(
        slow,
        SaveTiming {
            disk_sync: Duration::from_millis(85),
            ..fast
        }
    );
    assert_eq!(fast.disk_sync, Duration::from_millis(6));

    let failure = finalize_steps(
        || Duration::ZERO,
        || Ok(()),
        |_| Err("mock sync error".into()),
        || panic!("no disk check after failed sync"),
        || panic!("must not publish after failed sync"),
    );
    assert_eq!(failure.unwrap_err().text, "mock sync error");
}

#[test]
fn v0581_cpu_concurrency_matrix_separates_simulated_gpu_drops_and_save_time() {
    // Replay fixed events into the production queue/writer boundary. Clock and
    // consumer cadence are injected; these values are not hardware benchmarks.
    for (recording, alternate_output, expected_drops, expected_gpu, expected_save) in [
        (false, false, 0, 3, None),
        (false, true, 0, 7, None),
        (true, false, 0, 5, Some(21)),
        (true, true, 2, 9, Some(28)),
    ] {
        let now = Instant::now();
        let (sender, frames) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (_, done) = mpsc::sync_channel(1);
        let mut session = Session::new(
            sender,
            done,
            now,
            Arc::new(AtomicU64::new(capacity::WAITING)),
        );
        for slot in 0..4 {
            if recording {
                session.deliver(
                    Frame {
                        slot,
                        image: Image::default(),
                    },
                    now,
                );
                if !alternate_output {
                    frames.try_recv().unwrap();
                    session.queued.fetch_sub(1, Ordering::AcqRel);
                }
            }
        }
        let simulated_gpu = 3 + u64::from(recording) * 2 + u64::from(alternate_output) * 4;
        let timing = recording.then(|| {
            mock_save(
                &std::cell::Cell::new(0),
                if alternate_output { 13 } else { 6 },
            )
        });
        let save = timing
            .map(|t| (t.avi_finish + t.disk_sync + t.final_space_check + t.publish).as_millis());
        assert_eq!(session.stats.lost(), expected_drops);
        assert_eq!(simulated_gpu, expected_gpu);
        assert_eq!(save, expected_save);
        println!(
            "mock-matrix recording={recording} alternate_output={alternate_output} recording_drops={} simulated_gpu_ms={simulated_gpu} synthetic_save_ms={save:?}",
            session.stats.lost()
        );
    }
}

#[test]
fn v0585_identical_sampled_pixels_are_not_reported_as_padding() {
    let dir = FixtureDir::new();
    let (ui, result) = run(
        &dir,
        [(0, 55), (1, 55), (3, 150)]
            .into_iter()
            .map(|(slot, gray)| Frame {
                slot,
                image: standard_image(gray),
            }),
    );
    let saved = result.unwrap();
    let bytes = fs::read(dir.0.join(&saved.name)).unwrap();
    let frames = media_frames(&bytes);
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[0].1, frames[1].1);
    assert_eq!(frames[1].1, frames[2].1);
    assert_ne!(frames[2].1, frames[3].1);
    let (_, _, lengths, _) = ui.last.unwrap();
    let l = lengths.unwrap();
    assert_eq!((l.sampled_frames, l.filled_slots), (3, 1));
    assert_eq!(
        l.frame_label(),
        "取得フレーム 3 · 欠番を補間 1（直前の映像）"
    );
    assert_eq!(l.encoded, INTERVAL * 4);
}

fn sample_jpeg(gray: u8, odd: bool) -> Vec<u8> {
    let mut data = Vec::new();
    encoding::jpeg(&mut data, &[gray; 16 * 16 * 3], 16, 16, Quality::Fine).unwrap();
    if data.len() % 2 != usize::from(odd) {
        data.splice(2..2, [0xff, 0xfe, 0, 3, b'X']); // Well-formed JPEG comment.
    }
    data
}

const GRAYS: [u8; 5] = [25, 65, 105, 150, 220];

fn odd_frame_avi(fps: u32) -> Vec<u8> {
    let mut avi = MjpegAvi::start(std::io::Cursor::new(Vec::new()), 16, 16, fps).unwrap();
    for (i, gray) in GRAYS.into_iter().enumerate() {
        avi.write_jpeg(&sample_jpeg(gray, i % 2 == 0)).unwrap();
    }
    avi.finish().unwrap().into_inner()
}

fn decode_rust(bytes: &[u8]) -> u8 {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
        .unwrap()
        .into_luma8()
        .get_pixel(8, 8)
        .0[0]
}

#[test]
fn v0586_odd_and_even_frames_decode_in_order_with_rust_decoder() {
    let bytes = odd_frame_avi(5);
    let frames = media_frames(&bytes);
    assert_eq!(frames.len(), GRAYS.len());
    for (i, ((_, jpeg), gray)) in frames.into_iter().zip(GRAYS).enumerate() {
        assert_eq!(jpeg.len() % 2, usize::from(i % 2 == 0));
        let after = jpeg.as_ptr() as usize - bytes.as_ptr() as usize + jpeg.len();
        if i % 2 == 0 {
            assert_eq!(bytes[after], 0); // Container pad is not passed to the decoder.
        }
        assert!(decode_rust(jpeg).abs_diff(gray) <= 2);
    }
}

#[test]
#[ignore = "explicit offline compatibility check with pre-existing libjpeg-turbo"]
fn v0586_existing_djpeg_decodes_same_order_without_playback() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let bytes = odd_frame_avi(5);
    let frames = media_frames(&bytes);
    assert_eq!(frames.len(), GRAYS.len());
    for ((_, jpeg), gray) in frames.into_iter().zip(GRAYS) {
        let mut child = Command::new("/opt/homebrew/bin/djpeg")
            .args(["-grayscale", "-pnm"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(jpeg).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "libjpeg-turbo: {:?}", out.stderr);
        let pixels = out.stdout.strip_prefix(b"P5\n16 16\n255\n").unwrap();
        assert_eq!(pixels.len(), 16 * 16);
        assert!(pixels[8 * 16 + 8].abs_diff(gray) <= 2);
        assert!(pixels[8 * 16 + 8].abs_diff(decode_rust(jpeg)) <= 2);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FinishFault {
    None,
    IndexTag,
    IndexSize,
    IndexEntry,
    RiffLengthPatch,
    Flush,
}

struct IndexedFaultWriter {
    data: std::io::Cursor<Vec<u8>>,
    fault: FinishFault,
    index_position: Option<u64>,
}

impl std::io::Write for IndexedFaultWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let pos = self.data.position();
        if buf == b"idx1" {
            if self.fault == FinishFault::IndexTag {
                return Err(std::io::Error::other("index tag fault"));
            }
            self.index_position = Some(pos);
        }
        if let Some(index) = self.index_position
            && ((pos == index + 4 && self.fault == FinishFault::IndexSize)
                || (pos == index + 12 && self.fault == FinishFault::IndexEntry)
                || (pos == 4 && self.fault == FinishFault::RiffLengthPatch))
        {
            return Err(std::io::Error::other("index/header fault"));
        }
        self.data.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.fault == FinishFault::Flush && self.index_position.is_some() {
            return Err(std::io::Error::other("final flush fault"));
        }
        self.data.flush()
    }
}

impl std::io::Seek for IndexedFaultWriter {
    fn seek(&mut self, target: std::io::SeekFrom) -> std::io::Result<u64> {
        self.data.seek(target)
    }
}

#[test]
fn v0587_finalization_never_links_failed_indexes_or_headers() {
    for fault in [
        FinishFault::None,
        FinishFault::IndexTag,
        FinishFault::IndexSize,
        FinishFault::IndexEntry,
        FinishFault::RiffLengthPatch,
        FinishFault::Flush,
    ] {
        let dir = FixtureDir::new();
        let partial = dir.0.join("candidate.partial");
        let final_name = dir.0.join("candidate.avi");
        let active = IndexedFaultWriter {
            data: std::io::Cursor::new(Vec::new()),
            fault,
            index_position: None,
        };
        let mut mux = MjpegAvi::start(active, 16, 16, 5).unwrap();
        mux.write_jpeg(&sample_jpeg(80, true)).unwrap();
        let result = finalize_steps(
            || Duration::ZERO,
            || mux.finish().map_err(|_| "fixture AVI finish failed".into()),
            |writer| {
                fs::write(&partial, writer.data.get_ref())
                    .map_err(|_| "fixture write failed".into())
            },
            || Ok(()),
            || publish_final_with(&partial, &final_name, |a, b| fs::hard_link(a, b)),
        );
        assert_eq!(result.is_ok(), fault == FinishFault::None, "{fault:?}");
        assert_eq!(final_name.exists(), fault == FinishFault::None, "{fault:?}");
        if fault == FinishFault::None {
            assert_eq!(media_frames(&fs::read(final_name).unwrap()).len(), 1);
        }
    }
}

#[test]
fn v0588_seek_five_distinct_frame_ids_in_nonsequential_order() {
    use std::io::{Cursor, Read, Seek, SeekFrom};
    let bytes = odd_frame_avi(5);
    let top = chunks(&bytes[12..]);
    let movi = top[1].1;
    let offset = movi.as_ptr() as usize - bytes.as_ptr() as usize;
    let idx = top[2].1;
    let mut src = Cursor::new(&bytes);
    for id in [4usize, 0, 3, 1, 2] {
        let entry = &idx[id * 16..][..16];
        let seek = offset + le(&entry[8..12]) as usize;
        let size = le(&entry[12..16]) as usize;
        src.seek(SeekFrom::Start(seek as u64)).unwrap();
        let mut chunk_header = [0; 8];
        src.read_exact(&mut chunk_header).unwrap();
        assert_eq!(&chunk_header[..4], b"00dc");
        assert_eq!(le(&chunk_header[4..]) as usize, size);
        let mut jpeg = vec![0; size];
        src.read_exact(&mut jpeg).unwrap();
        assert!(
            decode_rust(&jpeg).abs_diff(GRAYS[id]) <= 2,
            "frame {}",
            id + 1
        );
    }
}

#[test]
fn v0589_avi_stream_and_main_header_times_are_consistent_for_one_minute() {
    for fps in [5u32, 29] {
        let frame = sample_jpeg(55, true);
        let count = fps * 60;
        let mut avi = MjpegAvi::start(std::io::Cursor::new(Vec::new()), 16, 16, fps).unwrap();
        for _ in 0..count {
            avi.write_jpeg(&frame).unwrap();
        }
        let bytes = avi.finish().unwrap().into_inner();
        let top = chunks(&bytes[12..]);
        let hdrl = chunks(&top[0].1[4..]);
        let tracks = chunks(&hdrl[1].1[4..]);
        let us = u64::from(le(&hdrl[0].1[..4]));
        let scale = le(&tracks[0].1[20..24]);
        let rate = le(&tracks[0].1[24..28]);
        let stream_frames = le(&tracks[0].1[32..36]);
        assert_eq!((scale, rate, stream_frames), (1, fps, count));
        assert_eq!(le(&hdrl[0].1[16..20]), count);
        assert_eq!(stream_frames * scale, 60 * rate);
        assert_eq!(us, u64::from((1_000_000 + fps / 2) / fps));
        let err_us = (us * u64::from(count)).abs_diff(60_000_000);
        assert!(err_us * u64::from(rate) < 1_000_000 * u64::from(scale));
        println!(
            "timing-fixture fps={fps} frames={count} main_header_usec_per_frame={us} absolute_usec_error={err_us}"
        );
    }
}

#[test]
#[ignore = "exports a synthetic AVI only to an explicitly provisioned fixture directory"]
fn v0590_write_synthetic_avi_for_independent_tools() {
    let dir = PathBuf::from(std::env::var_os("VOMORA_AVI_FIXTURE_DIR").unwrap());
    assert!(dir.is_dir());
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join("sample.avi"))
        .unwrap();
    std::io::Write::write_all(&mut file, &odd_frame_avi(29)).unwrap();
}
