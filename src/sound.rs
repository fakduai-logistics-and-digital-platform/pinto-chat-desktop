//! New-message sounds. The OS notification paths are silent (macOS posts no
//! sound, Windows toasts are marked silent), so the app plays its own. Five
//! short sounds are synthesized in code (no audio files), cached on first use
//! and played on a short-lived audio thread. Notifications play at most once
//! every 1.2 s, so a burst of messages is one sound.

use std::{
    f32::consts::TAU,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use crate::persist::NotifySound;

const RATE: u32 = 44_100;
const MIN_GAP_MS: u64 = 1_200;

static LAST_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One voice: a frequency that may glide, partials, attack and decay.
struct Note {
    start: f32,
    len: f32,
    freq: f32,
    /// Frequency at the end of the note (a glide), or the same as `freq`.
    to: f32,
    /// `(multiple of freq, level)` overtones added to the fundamental.
    partials: &'static [(f32, f32)],
    attack: f32,
    decay: f32,
    gain: f32,
}

fn render(notes: &[Note]) -> Vec<f32> {
    let total = notes
        .iter()
        .map(|n| n.start + n.len)
        .fold(0.0_f32, f32::max);
    let mut out = vec![0.0_f32; (total * RATE as f32) as usize + 1];
    for n in notes {
        let s0 = (n.start * RATE as f32) as usize;
        let len = (n.len * RATE as f32) as usize;
        let mut phase = 0.0_f32;
        for i in 0..len {
            let t = i as f32 / RATE as f32;
            let f = n.freq + (n.to - n.freq) * (t / n.len);
            phase += TAU * f / RATE as f32;
            let mut v = phase.sin();
            for (mult, level) in n.partials {
                v += level * (phase * mult).sin();
            }
            let env = (t / n.attack).min(1.0) * (-t * n.decay).exp();
            // A short fade at the very end so nothing clicks.
            let tail = ((len - i) as f32 / (0.01 * RATE as f32)).min(1.0);
            if let Some(o) = out.get_mut(s0 + i) {
                *o += v * env * tail * n.gain;
            }
        }
    }
    out
}

fn synth(kind: NotifySound) -> Vec<f32> {
    let note = |start, len, freq, to, partials, attack, decay, gain| Note {
        start,
        len,
        freq,
        to,
        partials,
        attack,
        decay,
        gain,
    };
    match kind {
        // Two bright notes rising, E6 then A6.
        NotifySound::Chime => render(&[
            note(0.0, 0.32, 1318.5, 1318.5, &[(2.0, 0.18)], 0.006, 9.0, 0.16),
            note(0.09, 0.42, 1760.0, 1760.0, &[(2.0, 0.18)], 0.006, 9.0, 0.16),
        ]),
        // A short, round knock with a quick downward glide.
        NotifySound::Pop => render(&[note(
            0.0,
            0.14,
            620.0,
            380.0,
            &[(2.0, 0.08)],
            0.003,
            28.0,
            0.32,
        )]),
        // One struck bell, with slightly inharmonic overtones and a long tail.
        NotifySound::Bell => render(&[note(
            0.0,
            0.9,
            987.8,
            987.8,
            &[(2.76, 0.32), (5.4, 0.12), (8.93, 0.05)],
            0.002,
            4.5,
            0.13,
        )]),
        // Two quick upward blips, like bubbles.
        NotifySound::Bubble => render(&[
            note(0.0, 0.09, 500.0, 950.0, &[], 0.004, 18.0, 0.22),
            note(0.1, 0.11, 620.0, 1250.0, &[], 0.004, 16.0, 0.2),
        ]),
        // A doorbell: G5 then E5, mellow and a little longer.
        NotifySound::DingDong => render(&[
            note(
                0.0,
                0.45,
                783.99,
                783.99,
                &[(2.0, 0.25), (3.0, 0.08)],
                0.004,
                6.0,
                0.15,
            ),
            note(
                0.26,
                0.6,
                659.25,
                659.25,
                &[(2.0, 0.25), (3.0, 0.08)],
                0.004,
                5.0,
                0.15,
            ),
        ]),
    }
}

fn samples(kind: NotifySound) -> &'static [f32] {
    static CACHE: [OnceLock<Vec<f32>>; NotifySound::ALL.len()] =
        [const { OnceLock::new() }; NotifySound::ALL.len()];
    let i = NotifySound::ALL
        .iter()
        .position(|k| *k == kind)
        .unwrap_or(0);
    CACHE[i].get_or_init(|| synth(kind))
}

fn play_now(kind: NotifySound) {
    let _ = std::thread::Builder::new()
        .name("pinto-sound".into())
        .spawn(move || {
            // The stream must stay alive until the sound ends.
            let Ok((_stream, handle)) = rodio::OutputStream::try_default() else {
                log::warn!("sound: no audio output");
                return;
            };
            match rodio::Sink::try_new(&handle) {
                Ok(sink) => {
                    sink.append(rodio::buffer::SamplesBuffer::new(
                        1,
                        RATE,
                        samples(kind).to_vec(),
                    ));
                    sink.sleep_until_end();
                }
                Err(e) => log::warn!("sound: {e}"),
            }
        });
}

/// For a new message: plays `kind` unless a sound played in the last 1.2 s.
pub fn play_notification(kind: NotifySound) {
    let now = now_ms();
    let last = LAST_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < MIN_GAP_MS
        || LAST_MS
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    play_now(kind);
}

/// For the settings picker: always plays.
pub fn preview(kind: NotifySound) {
    play_now(kind);
}

#[cfg(test)]
mod tests {
    use crate::persist::NotifySound;

    /// `PINTO_WRITE_WAV=dir cargo test write_wavs` writes every sound as a
    /// .wav, to listen to them outside the app.
    #[test]
    fn write_wavs() {
        let Ok(dir) = std::env::var("PINTO_WRITE_WAV") else {
            return;
        };
        for kind in NotifySound::ALL {
            let s = super::samples(kind);
            let data = (s.len() * 2) as u32;
            let mut b = Vec::with_capacity(44 + s.len() * 2);
            b.extend(b"RIFF");
            b.extend((36 + data).to_le_bytes());
            b.extend(b"WAVEfmt ");
            b.extend(16u32.to_le_bytes());
            b.extend(1u16.to_le_bytes());
            b.extend(1u16.to_le_bytes());
            b.extend(super::RATE.to_le_bytes());
            b.extend((super::RATE * 2).to_le_bytes());
            b.extend(2u16.to_le_bytes());
            b.extend(16u16.to_le_bytes());
            b.extend(b"data");
            b.extend(data.to_le_bytes());
            for v in s {
                b.extend(((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
            }
            std::fs::write(format!("{dir}/{kind:?}.wav"), b).unwrap();
        }
    }

    #[test]
    fn every_sound_is_short_quiet_and_fades_out() {
        for kind in NotifySound::ALL {
            let s = super::samples(kind);
            assert!(s.len() < 44_100, "{kind:?} under a second");
            let peak = s.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
            assert!(peak > 0.05 && peak < 0.6, "{kind:?} peak {peak}");
            assert!(s.last().unwrap().abs() < 0.01, "{kind:?} ends silent");
        }
    }
}
