//! What a guest plays, on its way to a loudspeaker. The network delivers it in bursts.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

/// Left and right.
pub type Sample = [i16; 2];

/// Waits for this much before it plays, so that small delays cannot be heard.
const RESERVE_MS: usize = 60;
/// More would be far behind the picture, so the oldest part is left out.
const MOST_MS: usize = 400;

/// Collects sound until it is played.
#[derive(Debug, Default)]
pub struct Sound(Mutex<Queue>);

#[derive(Debug, Default)]
struct Queue {
    samples: VecDeque<Sample>,
    /// Samples per second.
    rate: u32,
    /// Where the next sample to play is between the first two, from 0 to 1.
    position: f64,
    is_flowing: bool,
}

impl Queue {
    fn count(&self, milliseconds: usize) -> usize {
        usize::try_from(self.rate).unwrap_or_default() * milliseconds / 1000
    }

    fn next(&mut self, step: f64) -> Option<Sample> {
        let first = *self.samples.front()?;
        let second = self.samples.get(1).copied().unwrap_or(first);
        let between = |a: i16, b: i16| {
            let value = f64::from(a) + (f64::from(b) - f64::from(a)) * self.position;
            // It is between two numbers of this kind.
            value.round() as i16
        };
        let sample = [between(first[0], second[0]), between(first[1], second[1])];
        self.position += step;
        while self.position >= 1.0 {
            self.position -= 1.0;
            self.samples.pop_front();
        }
        Some(sample)
    }
}

impl Sound {
    fn with<T>(&self, work: impl FnOnce(&mut Queue) -> T) -> T {
        work(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn add(&self, rate: u32, samples: impl IntoIterator<Item = Sample>) {
        self.with(|queue| {
            if queue.rate != rate {
                *queue = Queue {
                    rate,
                    ..Queue::default()
                };
            }
            queue.samples.extend(samples);
            if queue.samples.len() > queue.count(MOST_MS) {
                let excess = queue.samples.len() - queue.count(RESERVE_MS);
                queue.samples.drain(..excess);
            }
        });
    }

    /// Nothing follows for now, so what is left does not have to wait for more.
    pub(crate) fn flush(&self) {
        self.with(|queue| queue.is_flowing = !queue.samples.is_empty());
    }

    pub(crate) fn clear(&self) {
        self.with(|queue| *queue = Queue::default());
    }

    /// Writes what comes next for a loudspeaker with `rate` samples per second, and silence if
    /// there is nothing. Returns whether there was something.
    pub fn play(&self, rate: u32, samples: &mut [Sample]) -> bool {
        self.with(|queue| {
            samples.fill([0; 2]);
            if !queue.is_flowing {
                queue.is_flowing =
                    !queue.samples.is_empty() && queue.samples.len() >= queue.count(RESERVE_MS);
            }
            if !queue.is_flowing || rate == 0 {
                return false;
            }
            let step = f64::from(queue.rate) / f64::from(rate);
            for sample in samples {
                match queue.next(step) {
                    Some(next) => *sample = next,
                    None => {
                        queue.is_flowing = false;
                        break;
                    }
                }
            }
            true
        })
    }
}

/// Reads 16-bit samples with the low byte first. The rest of an incomplete one is left out.
pub(crate) fn stereo(content: &[u8]) -> impl Iterator<Item = Sample> {
    let samples = content.as_chunks::<4>().0.iter();
    samples.map(|[a, b, c, d]| [i16::from_le_bytes([*a, *b]), i16::from_le_bytes([*c, *d])])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(sound: &Sound, rate: u32, count: usize) -> (bool, Vec<Sample>) {
        let mut samples = vec![[7; 2]; count];
        (sound.play(rate, &mut samples), samples)
    }

    #[test]
    fn it_waits_for_a_reserve_and_then_plays_everything() {
        let sound = Sound::default();
        assert_eq!(play(&sound, 1000, 2), (false, vec![[0; 2]; 2]));
        sound.add(1000, vec![[1, -1]; 59]);
        assert!(!play(&sound, 1000, 1).0);
        sound.add(1000, [[2, -2]]);
        let (is_playing, samples) = play(&sound, 1000, 61);
        assert!(is_playing);
        assert_eq!(
            samples.get(58..),
            Some([[1, -1], [2, -2], [0; 2]].as_slice())
        );
        assert!(!play(&sound, 1000, 1).0);
        sound.add(1000, [[3; 2]]);
        sound.flush();
        assert_eq!(play(&sound, 1000, 1), (true, vec![[3; 2]]));
    }

    #[test]
    fn it_stays_close_to_the_picture() {
        let sound = Sound::default();
        let count = |value: i16| [value; 2];
        sound.add(1000, (0..=400).map(count));
        assert_eq!(play(&sound, 1000, 1).1, [[341; 2]]);
    }

    #[test]
    fn loudspeakers_may_be_faster_or_slower() {
        let sound = Sound::default();
        sound.add(1000, (0..60).map(|value| [value * 10; 2]));
        assert_eq!(play(&sound, 2000, 4).1, [[0; 2], [5; 2], [10; 2], [15; 2]]);
        assert_eq!(play(&sound, 500, 3).1, [[20; 2], [40; 2], [60; 2]]);
        sound.add(500, [[1; 2]; 30]);
        assert_eq!(play(&sound, 500, 1).1, [[1; 2]]);
    }

    #[test]
    fn bytes_become_samples() {
        let samples: Vec<_> = stereo(&[1, 0, 0xff, 0xff, 0, 1, 2, 0, 9]).collect();
        assert_eq!(samples, [[1, -1], [256, 2]]);
    }
}
