//! Плавный переход между треками по точкам, которые присылает Яндекс: новый трек нарастает
//! от `inStart` до `inStop`, старый затихает от `outStart` до `outStop` и там кончается.

use std::f32::consts::FRAC_PI_2;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rodio::source::SeekError;
use rodio::{ChannelCount, Sample, SampleRate, Source};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FadeMarks {
    pub in_start: f32,
    pub in_stop: f32,
    pub out_start: f32,
    pub out_stop: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FadeWindow {
    pub out: (f32, f32),
    pub fade_in: (f32, f32),
}

pub fn plan(
    current_dur: f32,
    current_fade: Option<FadeMarks>,
    current_mix: Option<FadeMarks>,
    current_skip: bool,
    next_dur: f32,
    next_fade: Option<FadeMarks>,
    next_mix: Option<FadeMarks>,
    next_skip: bool,
    mix: bool,
) -> Option<FadeWindow> {
    if current_skip || next_skip || !current_dur.is_finite() || current_dur < 30.0 {
        return None;
    }
    if next_dur.is_finite() && next_dur > 0.0 && next_dur < 30.0 {
        return None;
    }

    if mix {
        if let Some(marked) = current_mix.or(current_fade) {
            let incoming = next_mix.or(next_fade);
            let out_end = marked.out_stop.clamp(0.0, current_dur);
            let out_start = marked.out_start.clamp(0.0, out_end);
            if out_end - out_start < 0.3 || out_start < current_dur * 0.5 {
                return None;
            }
            let raw_in_start = incoming.map_or(0.0, |f| f.in_start.max(0.0));
            let in_start = if raw_in_start < 0.08 { 0.0 } else { raw_in_start };
            if next_dur.is_finite() && next_dur > 0.0 && in_start >= next_dur {
                return None;
            }
            let out_span = out_end - out_start;
            let in_span = incoming
                .map(|f| f.in_stop - f.in_start)
                .filter(|&span| span >= 0.4)
                .map_or(out_span, |span| span.min(out_span.max(12.0)));
            return Some(FadeWindow { out: (out_start, out_end), fade_in: (in_start, in_start + in_span) });
        }
    }

    let out_end = current_fade
        .map(|f| f.out_stop)
        .filter(|&stop| stop >= current_dur * 0.5)
        .map_or(current_dur, |stop| stop.min(current_dur));
    let raw_out = current_fade.map_or(4.0, |f| (out_end - f.out_start).max(0.0));
    let base_out = raw_out.clamp(0.4, 6.0);
    let clamped_in_start = next_fade.map_or(0.0, |f| f.in_start.clamp(0.0, 2.5));
    let in_start = if clamped_in_start < 0.08 || (next_dur.is_finite() && next_dur > 0.0 && clamped_in_start >= next_dur * 0.15) {
        0.0
    } else {
        clamped_in_start
    };
    let raw_in = next_fade.map(|f| (f.in_stop - f.in_start).max(0.0));
    let (out_span, in_span) = match raw_in {
        Some(in_len) => {
            let out_s = base_out.min((in_len + 1.2).max(1.5));
            let in_s = in_len.clamp(out_s.min(0.5), (out_s + 1.0).min(6.0));
            (out_s, in_s)
        }
        None => {
            let out_s = base_out.min(4.0);
            (out_s, out_s)
        }
    };
    let out_start = (out_end - out_span).max(0.0);
    if out_end - out_start < 0.3 || out_start < current_dur * 0.5 {
        return None;
    }
    Some(FadeWindow { out: (out_start, out_end), fade_in: (in_start, in_start + in_span) })
}

pub fn anchor_out(out: (f32, f32), live_position: f32) -> (f32, f32) {
    let start = if live_position.is_finite() && live_position > out.0 { live_position } else { out.0 };
    let stop = out.1.max(start + 0.35);
    (start, stop)
}

/// Затухание играющего трека. Пока его не включили, трек играет до конца как обычно.
#[derive(Clone, Default)]
pub struct FadeOut(Arc<AtomicU64>);

impl FadeOut {
    /// Начало и конец затухания в секундах от начала трека.
    pub fn arm(&self, start: f32, stop: f32) {
        // Старший бит отмечает, что затухание включено: точки всегда неотрицательные.
        self.0.store(1 << 63 | (start.max(0.0).to_bits() as u64) << 32 | stop.max(0.0).to_bits() as u64, Ordering::Release);
    }

    fn get(&self) -> Option<(f32, f32)> {
        let bits = self.0.load(Ordering::Acquire);
        (bits != 0).then(|| (f32::from_bits((bits >> 32) as u32 & 0x7fff_ffff), f32::from_bits(bits as u32)))
    }
}

/// Доля пути от `start` до `stop`, от 0 до 1.
fn part(position: f32, (start, stop): (f32, f32)) -> f32 {
    if stop <= start {
        return if position >= start { 1.0 } else { 0.0 };
    }
    ((position - start) / (stop - start)).clamp(0.0, 1.0)
}

/// Громкость по плавной S-кривой: в начале и в конце окна она меняется медленно, без рывка,
/// а громкости двух треков в сумме дают единицу. С равной мощностью два громких места
/// складывались в перегруз посередине перехода — так он звучал резко.
pub fn gain(position: f32, fade_in: Option<(f32, f32)>, fade_out: Option<(f32, f32)>) -> f32 {
    let rise = fade_in.map_or(1.0, |range| (part(position, range) * FRAC_PI_2).sin().powi(2));
    let fall = fade_out.map_or(1.0, |range| (part(position, range) * FRAC_PI_2).cos().powi(2));
    rise * fall
}

pub struct Faded<S: Source> {
    source: S,
    fade_in: Option<(f32, f32)>,
    fade_out: FadeOut,
    /// Сыгранные кадры с последней перемотки и место, с которого начали считать.
    frames: u64,
    offset: f32,
    channel: u16,
    gain: f32,
}

impl<S: Source> Faded<S> {
    pub fn new(source: S, fade_in: Option<(f32, f32)>, fade_out: FadeOut) -> Self {
        Self { source, fade_in, fade_out, frames: 0, offset: 0.0, channel: 0, gain: 1.0 }
    }

    fn place(&self) -> f32 {
        self.offset + self.frames as f32 / self.source.sample_rate().get() as f32
    }
}

impl<S: Source> Iterator for Faded<S> {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        // Громкость считается раз на кадр, чтобы каналы шли вместе.
        if self.channel == 0 {
            let position = self.place();
            let fade_out = self.fade_out.get();
            if fade_out.is_some_and(|(_, stop)| position >= stop) {
                return None;
            }
            self.gain = gain(position, self.fade_in, fade_out);
        }
        let sample = self.source.next()?;
        self.channel += 1;
        if self.channel >= self.source.channels().get() {
            self.channel = 0;
            self.frames += 1;
        }
        Some(sample * self.gain)
    }
}

impl<S: Source> Source for Faded<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.source.current_span_len()
    }

    fn channels(&self) -> ChannelCount {
        self.source.channels()
    }

    fn sample_rate(&self) -> SampleRate {
        self.source.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.source.total_duration()
    }

    fn try_seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.source.try_seek(position)?;
        self.offset = position.as_secs_f32();
        self.frames = 0;
        self.channel = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_follows_points() {
        assert_eq!(gain(5.0, None, None), 1.0);
        assert_eq!(gain(0.0, Some((0.0, 1.5)), None), 0.0);
        assert!((gain(1.5, Some((0.0, 1.5)), None) - 1.0).abs() < 1e-6);
        assert!((gain(118.2, None, Some((118.2, 123.2))) - 1.0).abs() < 1e-6);
        assert!(gain(123.2, None, Some((118.2, 123.2))).abs() < 1e-6);
        // Посередине оба трека звучат вполовину: вместе — как один.
        let middle = gain(0.75, Some((0.0, 1.5)), None);
        assert!((middle - 0.5).abs() < 1e-4, "{middle}");
        assert!((gain(0.3, Some((0.0, 1.5)), None) + gain(0.3, None, Some((0.0, 1.5))) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn fade_out_point_survives_packing() {
        let fade = FadeOut::default();
        assert_eq!(fade.get(), None);
        fade.arm(118.2, 123.2);
        assert_eq!(fade.get(), Some((118.2, 123.2)));
        fade.arm(0.0, 0.0);
        assert_eq!(fade.get(), Some((0.0, 0.0)));
    }

    #[test]
    fn source_rises_and_ends_after_fade_out() {
        let fade = FadeOut::default();
        let sine = rodio::source::SineWave::new(441.0).take_duration(Duration::from_secs(3));
        let mut faded = Faded::new(sine, Some((0.0, 1.0)), fade.clone());
        let rate = faded.sample_rate().get() as f32;
        let first: Vec<f32> = faded.by_ref().take((rate * 0.1) as usize).collect();
        assert!(first.iter().all(|x| x.abs() <= 0.16), "первые 0,1 с ещё тихие");
        fade.arm(1.5, 2.0);
        let rest = faded.count() as f32;
        // Источник кончился на точке конца затухания, а не через 3 секунды.
        assert!((rest / rate - 1.9).abs() < 0.01, "{}", rest / rate);
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn assert_window(w: Option<FadeWindow>, out: (f32, f32), fade_in: (f32, f32)) {
        let w = w.expect("expected FadeWindow");
        assert!(
            close(w.out.0, out.0) && close(w.out.1, out.1) && close(w.fade_in.0, fade_in.0) && close(w.fade_in.1, fade_in.1),
            "got {w:?}, expected out={out:?} fade_in={fade_in:?}"
        );
    }

    #[test]
    fn plan_skips_short_and_spoken_and_uses_four_seconds_unmarked() {
        assert_eq!(plan(25.0, None, None, false, 180.0, None, None, false, false), None);
        assert_eq!(plan(180.0, None, None, true, 180.0, None, None, false, false), None);
        assert_eq!(plan(180.0, None, None, false, 20.0, None, None, false, false), None);
        assert_eq!(plan(180.0, None, None, false, 180.0, None, None, true, false), None);
        assert_window(plan(180.0, None, None, false, 200.0, None, None, false, false), (176.0, 180.0), (0.0, 4.0));
    }

    #[test]
    fn plan_matches_musical_endings_and_intros() {
        let cold_out = Some(FadeMarks { in_start: 0.0, in_stop: 0.2, out_start: 178.6, out_stop: 179.0 });
        let cold_in = Some(FadeMarks { in_start: 0.5, in_stop: 0.7, out_start: 196.0, out_stop: 200.0 });
        assert_window(plan(180.0, cold_out, None, false, 200.0, cold_in, None, false, false), (178.6, 179.0), (0.5, 0.9));

        let long_out = Some(FadeMarks { in_start: 0.0, in_stop: 0.5, out_start: 160.0, out_stop: 174.0 });
        assert_window(plan(180.0, long_out, None, false, 200.0, cold_in, None, false, false), (172.5, 174.0), (0.5, 1.0));

        let slow_in = Some(FadeMarks { in_start: 0.3, in_stop: 4.3, out_start: 196.0, out_stop: 200.0 });
        assert_window(plan(180.0, cold_out, None, false, 200.0, slow_in, None, false, false), (178.6, 179.0), (0.3, 1.7));

        let long_in = Some(FadeMarks { in_start: 0.2, in_stop: 8.2, out_start: 196.0, out_stop: 200.0 });
        assert_window(plan(180.0, long_out, None, false, 200.0, long_in, None, false, false), (168.0, 174.0), (0.2, 6.2));
    }

    #[test]
    fn plan_respects_mix_wave_and_anchor_out_advances_late_handoff() {
        let mix_a = Some(FadeMarks { in_start: 0.0, in_stop: 5.0, out_start: 185.0, out_stop: 195.0 });
        let mix_b = Some(FadeMarks { in_start: 3.0, in_stop: 11.0, out_start: 195.0, out_stop: 205.0 });
        assert_window(plan(200.0, None, mix_a, false, 210.0, None, mix_b, false, true), (185.0, 195.0), (3.0, 11.0));

        let mix_b_short = Some(FadeMarks { in_start: 2.0, in_stop: 2.3, out_start: 195.0, out_stop: 205.0 });
        assert_window(plan(200.0, None, mix_a, false, 210.0, None, mix_b_short, false, true), (185.0, 195.0), (2.0, 12.0));

        let (start, stop) = anchor_out((176.0, 180.0), 177.25);
        assert!(close(start, 177.25) && close(stop, 180.0));
        let (late_start, late_stop) = anchor_out((178.6, 179.0), 178.9);
        assert!(close(late_start, 178.9) && close(late_stop, 179.25));
    }
}
