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

/// A point on the voice's timeline. Between keys everything glides
/// (smoothstep), so pitch and vowel color move like a singer's, not in steps.
#[derive(Clone, Copy)]
struct Key {
    t: f32,
    /// Pitch in Hz.
    f0: f32,
    /// Formants (Hz): the vowel's color.
    f1: f32,
    f2: f32,
    f3: f32,
    /// Voiced loudness 0..1.
    amp: f32,
    /// Consonant noise loudness 0..1 (the burst of ป and ต).
    noise: f32,
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    a + (b - a) * x * x * (3.0 - 2.0 * x)
}

fn at(keys: &[Key], t: f32) -> Key {
    let i = keys.iter().rposition(|k| k.t <= t).unwrap_or(0);
    let (a, b) = (keys[i], keys[(i + 1).min(keys.len() - 1)]);
    let x = if b.t > a.t {
        (t - a.t) / (b.t - a.t)
    } else {
        0.0
    };
    Key {
        t,
        f0: smooth(a.f0, b.f0, x),
        f1: smooth(a.f1, b.f1, x),
        f2: smooth(a.f2, b.f2, x),
        f3: smooth(a.f3, b.f3, x),
        amp: smooth(a.amp, b.amp, x),
        noise: smooth(a.noise, b.noise, x),
    }
}

/// How loud a harmonic at `f` comes out through formants f1..f3 (bandwidths
/// widen with frequency, as in a small child's vocal tract).
fn formant_gain(f: f32, k: &Key) -> f32 {
    let peak = |center: f32, bw: f32, level: f32| {
        let d = (f - center) / (bw * 0.5);
        level / (1.0 + d * d).sqrt()
    };
    peak(k.f1, 110.0, 1.0) + peak(k.f2, 170.0, 0.6) + peak(k.f3, 260.0, 0.25)
}

/// Additive formant synthesis: every harmonic of the pitch is a sine whose
/// level follows the vowel's formants and a soft spectral tilt. Smoother and
/// rounder than a pulse train through filters; a delayed vibrato adds life.
fn sing_keys(keys: &[Key]) -> Vec<f32> {
    let total = keys.last().map_or(0.0, |k| k.t);
    let n = (total * RATE as f32) as usize;
    let mut out = Vec::with_capacity(n);
    let mut phases = [0.0_f32; 12];
    let mut seed = 0x2545_F491_u32;
    let mut hp = 0.0_f32; // last noise sample, for a crude high-pass
    let mut vib_phase = 0.0_f32;
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let k = at(keys, t);
        // Vibrato grows in only on held notes (after ~0.12 s of a note).
        vib_phase += TAU * 5.8 / RATE as f32;
        let vib = 1.0 + 0.018 * vib_phase.sin() * ((t - 0.3) / 0.15).clamp(0.0, 1.0);
        let f0 = k.f0 * vib;
        let mut v = 0.0;
        for (h, phase) in phases.iter_mut().enumerate() {
            let f = f0 * (h + 1) as f32;
            if f > 7000.0 {
                break;
            }
            *phase = (*phase + f / RATE as f32).fract();
            let tilt = 1.0 / ((h + 1) as f32).powf(0.9);
            v += (TAU * *phase).sin() * tilt * formant_gain(f, &k);
        }
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let white = (seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
        let burst = white - hp; // tilts the noise up, like a plosive
        hp = white;
        // A touch of breath through the vowel, as children's voices have.
        let breath = burst * 0.008 * k.amp;
        out.push(v * k.amp * 0.22 + burst * k.noise * 0.05 + breath);
    }
    out
}

/// "ปิน-โต~" sung by a child: ปิน on E5, โต sliding up to A5, a little lift
/// to C6 and back, then a soft sparkle.
fn pinto_voice() -> Vec<f32> {
    // Child formants (higher than an adult's): อิ ~ 350/3000/3700,
    // น nasal ~ 300/2100/2900, โอ ~ 560/1050/3000.
    let key = |t, f0, (f1, f2, f3): (f32, f32, f32), amp, noise| Key {
        t,
        f0,
        f1,
        f2,
        f3,
        amp,
        noise,
    };
    let i_ = (350.0, 3000.0, 3700.0);
    let n_ = (300.0, 2100.0, 2900.0);
    let o_ = (560.0, 1050.0, 3000.0);
    let keys = [
        key(0.000, 659.3, i_, 0.0, 0.9), // ป: a short burst
        key(0.012, 659.3, i_, 0.0, 0.0),
        key(0.030, 659.3, i_, 1.0, 0.0), // อิ on E5
        key(0.130, 670.0, i_, 0.95, 0.0),
        key(0.165, 680.0, n_, 0.55, 0.0), // into น, humming
        key(0.205, 690.0, n_, 0.40, 0.0),
        key(0.225, 700.0, o_, 0.0, 0.0), // ต closure: silence
        key(0.236, 760.0, o_, 0.0, 0.8), // ต: a crisp burst
        key(0.246, 784.0, o_, 0.0, 0.0),
        key(0.265, 784.0, o_, 1.0, 0.0), // โอ starting on G5
        key(0.330, 880.0, o_, 1.0, 0.0), // slides up to A5
        key(0.440, 880.0, o_, 0.95, 0.0),
        key(0.500, 1046.5, o_, 0.90, 0.0), // a little lift to C6
        key(0.560, 880.0, o_, 0.80, 0.0),  // and back down to A5
        key(0.760, 870.0, o_, 0.0, 0.0),   // fades away
    ];
    let mut v = sing_keys(&keys);
    normalize(&mut v, 0.3);
    // A soft sparkle (A6, E7) as the voice fades.
    let sparkle = render(&[
        Note {
            start: 0.0,
            len: 0.22,
            freq: 1760.0,
            to: 1760.0,
            partials: &[],
            attack: 0.004,
            decay: 14.0,
            gain: 0.05,
        },
        Note {
            start: 0.07,
            len: 0.3,
            freq: 2637.0,
            to: 2637.0,
            partials: &[],
            attack: 0.004,
            decay: 12.0,
            gain: 0.04,
        },
    ]);
    let start = (0.62 * RATE as f32) as usize;
    v.resize((start + sparkle.len()).max(v.len()), 0.0);
    for (i, s) in sparkle.iter().enumerate() {
        v[start + i] += s;
    }
    normalize(&mut v, 0.32);
    v
}

/// Scales so the loudest sample is `peak`.
fn normalize(v: &mut [f32], peak: f32) {
    let max = v.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
    if max > 0.0 {
        for s in v.iter_mut() {
            *s *= peak / max;
        }
    }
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
        NotifySound::Pinto => pinto_voice(),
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
