//! Bounded PCM16-to-WAV buffering for output routes that cannot use CPAL
//! without risking an implicit move to the system default.
use crate::{openai_realtime_tts::PcmPacket, tts_failure::{REALTIME_BUFFER_CAPACITY, REALTIME_BUFFER_INCOMPLETE, REALTIME_BUFFER_TIMEOUT, SpeechFailure}};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

const HEADER_BYTES: usize = 44;
const POLL: Duration = Duration::from_millis(10);
const ROUTE_POLL: Duration = Duration::from_millis(100);
pub(super) const MAX_PCM_BYTES: usize = 48 * 1024 * 1024;
pub(super) const MAX_WAIT: Duration = Duration::from_secs(200);

fn invalid_pcm() -> SpeechFailure {
    SpeechFailure::Failed(REALTIME_BUFFER_INCOMPLETE.into())
}

fn ensure_active(cancel: &AtomicBool) -> Result<(), SpeechFailure> {
    if cancel.load(Ordering::Acquire) {
        Err(SpeechFailure::Cancelled(None))
    } else {
        Ok(())
    }
}

pub(super) fn collect_then_play(
    chunks: Receiver<PcmPacket>,
    rate: u32,
    cancel: &AtomicBool,
    max_pcm_bytes: usize,
    timeout: Duration,
    check_route: impl FnMut() -> Result<(), SpeechFailure>,
    play: impl FnOnce(Vec<u8>) -> Result<(), SpeechFailure>,
) -> Result<(), SpeechFailure> {
    let wav = collect(chunks, rate, cancel, max_pcm_bytes, timeout, check_route)?;
    ensure_active(cancel)?;
    play(wav)
}

fn remaining_time(started: Instant, timeout: Duration) -> Result<Duration, SpeechFailure> {
    let remaining = timeout.saturating_sub(started.elapsed());
    if remaining.is_zero() { Err(SpeechFailure::Failed(REALTIME_BUFFER_TIMEOUT.into())) }
    else { Ok(remaining) }
}

fn collect(
    chunks: Receiver<PcmPacket>,
    rate: u32,
    cancel: &AtomicBool,
    max_pcm_bytes: usize,
    timeout: Duration,
    mut check_route: impl FnMut() -> Result<(), SpeechFailure>,
) -> Result<Vec<u8>, SpeechFailure> {
    ensure_active(cancel)?;
    let byte_rate = rate
        .checked_mul(2)
        .filter(|&value| value != 0)
        .ok_or_else(invalid_pcm)?;
    let started = Instant::now();
    let mut next_route_check = Duration::ZERO;
    // Reserve the header now so completed audio never needs a second PCM buffer.
    let mut wav = vec![0; HEADER_BYTES];

    loop {
        ensure_active(cancel)?;
        let elapsed = started.elapsed();
        remaining_time(started, timeout)?;
        if elapsed >= next_route_check {
            check_route()?;
            next_route_check = elapsed + ROUTE_POLL;
        }
        ensure_active(cancel)?;
        let packet = chunks.recv_timeout(POLL.min(remaining_time(started, timeout)?));
        ensure_active(cancel)?;
        remaining_time(started, timeout)?;
        match packet {
            Ok(PcmPacket::Data(bytes)) => {
                if bytes.is_empty() {
                    return Err(invalid_pcm());
                }
                let received = wav.len() - HEADER_BYTES;
                if bytes.len() > max_pcm_bytes.saturating_sub(received) {
                    return Err(SpeechFailure::Failed(REALTIME_BUFFER_CAPACITY.into()));
                }
                wav.extend_from_slice(&bytes);
            }
            Ok(PcmPacket::Complete) => {
                ensure_active(cancel)?;
                check_route()?;
                ensure_active(cancel)?;
                remaining_time(started, timeout)?;
                let size = u32::try_from(wav.len() - HEADER_BYTES)
                    .ok()
                    .filter(|&value| value != 0 && value.is_multiple_of(2))
                    .ok_or_else(invalid_pcm)?;
                let riff_size = 36_u32.checked_add(size).ok_or_else(invalid_pcm)?;
                wav[0..4].copy_from_slice(b"RIFF");
                wav[4..8].copy_from_slice(&riff_size.to_le_bytes());
                wav[8..16].copy_from_slice(b"WAVEfmt ");
                wav[16..20].copy_from_slice(&16_u32.to_le_bytes());
                wav[20..22].copy_from_slice(&1_u16.to_le_bytes()); // linear PCM
                wav[22..24].copy_from_slice(&1_u16.to_le_bytes()); // mono
                wav[24..28].copy_from_slice(&rate.to_le_bytes());
                wav[28..32].copy_from_slice(&byte_rate.to_le_bytes());
                wav[32..34].copy_from_slice(&2_u16.to_le_bytes());
                wav[34..36].copy_from_slice(&16_u16.to_le_bytes());
                wav[36..40].copy_from_slice(b"data");
                wav[40..44].copy_from_slice(&size.to_le_bytes());
                return Ok(wav);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                ensure_active(cancel)?;
                return Err(invalid_pcm());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, sync_channel};

    fn packets(input: Vec<PcmPacket>) -> Receiver<PcmPacket> {
        let (tx, rx) = channel();
        for packet in input {
            tx.send(packet).unwrap();
        }
        rx
    }

    #[test]
    fn validated_complete_preserves_samples_and_mono_duration() {
        let input = packets(vec![
            PcmPacket::Data(vec![1, 2]),
            PcmPacket::Data(vec![3, 4]),
            PcmPacket::Complete,
        ]);
        let mut routes_checked = 0;
        let wav = collect(input, 24_000, &AtomicBool::new(false), 16, MAX_WAIT, || {
            routes_checked += 1;
            Ok(())
        })
        .unwrap();
        assert!(routes_checked >= 2);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[4..8], &40_u32.to_le_bytes());
        assert_eq!(&wav[22..24], &1_u16.to_le_bytes());
        assert_eq!(&wav[24..28], &24_000_u32.to_le_bytes());
        assert_eq!(&wav[28..32], &48_000_u32.to_le_bytes());
        assert_eq!(&wav[40..44], &4_u32.to_le_bytes());
        assert_eq!(&wav[44..], &[1, 2, 3, 4]);
    }

    #[test]
    fn no_audio_buffer_for_truncation_invalid_data_or_bound() {
        for invalid in [
            vec![PcmPacket::Data(vec![1, 2])],
            vec![PcmPacket::Data(vec![1]), PcmPacket::Complete],
            vec![PcmPacket::Complete],
            vec![PcmPacket::Data(vec![1, 2, 3, 4]), PcmPacket::Complete],
        ] {
            assert!(matches!(
                collect(
                    packets(invalid),
                    24_000,
                    &AtomicBool::new(false),
                    2,
                    MAX_WAIT,
                    || Ok(())
                ),
                Err(SpeechFailure::Failed(_))
            ));
        }
    }

    #[test]
    fn cancellation_or_route_loss_at_final_packet_discards_all_pcm() {
        let input = || packets(vec![PcmPacket::Data(vec![1, 2]), PcmPacket::Complete]);
        let cancel = AtomicBool::new(false);
        let mut checks = 0;
        assert_eq!(
            collect(input(), 24_000, &cancel, MAX_PCM_BYTES, MAX_WAIT, || {
                checks += 1;
                if checks == 2 {
                    cancel.store(true, Ordering::Release);
                }
                Ok(())
            }),
            Err(SpeechFailure::Cancelled(None))
        );
        let mut checks = 0;
        assert_eq!(
            collect(
                input(),
                24_000,
                &AtomicBool::new(false),
                MAX_PCM_BYTES,
                MAX_WAIT,
                || {
                    checks += 1;
                    if checks == 2 {
                        return Err("pinned route lost".to_string().into());
                    }
                    Ok(())
                }
            ),
            Err(SpeechFailure::Failed("pinned route lost".into()))
        );
    }

    #[test]
    fn reconcile_v0046_playback_entry_accepts_only_complete_and_even_buffers() {
        for (input, plays) in [
            (vec![PcmPacket::Data(vec![1]), PcmPacket::Data(vec![2, 3, 4]), PcmPacket::Complete], true),
            (vec![PcmPacket::Data(vec![1, 2])], false),
            (vec![PcmPacket::Data(vec![1, 2, 3]), PcmPacket::Complete], false),
            (vec![PcmPacket::Complete], false),
        ] {
            let mut calls = 0;
            let result = collect_then_play(packets(input), 24_000, &AtomicBool::new(false), 4, MAX_WAIT, || Ok(()), |wav| {
                calls += 1;
                assert_eq!(&wav[HEADER_BYTES..], &[1, 2, 3, 4]);
                Ok(())
            });
            assert_eq!(result.is_ok(), plays);
            assert_eq!(calls, usize::from(plays));
        }
    }

    #[test]
    fn buffering_has_distinct_end_reasons_and_never_calls_player_on_failure() {
        use crate::tts_failure::classify_speech_failure_category;
        for (size, time, want, category) in [
            (1, MAX_WAIT, REALTIME_BUFFER_CAPACITY, "realtime_buffer_capacity"),
            (4, Duration::ZERO, REALTIME_BUFFER_TIMEOUT, "realtime_buffer_timeout"),
            (4, MAX_WAIT, REALTIME_BUFFER_INCOMPLETE, "realtime_buffer_incomplete"),
        ] {
            let (tx, rx) = sync_channel(1);
            tx.send(PcmPacket::Data(vec![1, 2])).unwrap();
            let result = if size == 4 && time == MAX_WAIT {
                drop(tx);
                collect_then_play(rx, 24_000, &AtomicBool::new(false), size, time, || Ok(()), |_| panic!("truncated audio"))
            } else {
                let res = collect_then_play(rx, 24_000, &AtomicBool::new(false), size, time, || Ok(()), |_| panic!("rejected audio"));
                assert!(tx.send(PcmPacket::Complete).is_err());
                res
            };
            assert_eq!(result, Err(SpeechFailure::Failed(want.into())));
            assert_eq!(classify_speech_failure_category(want), category);
        }
    }

    #[test]
    fn cancellation_during_buffering_releases_receiver_before_late_completion() {
        let (tx, rx) = sync_channel(1);
        tx.send(PcmPacket::Data(vec![1, 2])).unwrap();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let mut checks = 0;
        let result = collect_then_play(rx, 24_000, &cancel, 4, MAX_WAIT, || {
            checks += 1;
            if checks == 2 { cancel.store(true, Ordering::Release); }
            Ok(())
        }, |_| panic!("cancelled buffer must never play"));
        assert_eq!(result, Err(SpeechFailure::Cancelled(None)));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(tx.send(PcmPacket::Complete).is_err());
    }

    #[test]
    fn stalled_receiver_is_bounded_and_unblocks_a_pending_sender() {
        let (tx, rx) = sync_channel(1);
        tx.send(PcmPacket::Data(vec![1, 2])).unwrap();
        assert!(matches!(
            collect(
                rx,
                24_000,
                &AtomicBool::new(false),
                MAX_PCM_BYTES,
                Duration::from_millis(25),
                || Ok(())
            ),
            Err(SpeechFailure::Failed(_))
        ));
        assert!(tx.send(PcmPacket::Complete).is_err());
    }
}
