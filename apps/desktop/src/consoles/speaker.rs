//! Plays what a guest plays on the usual loudspeaker of this computer.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use tracing::warn;
use whiter_console::{Sample, Screen};

/// How often to look whether the loudspeaker is still there.
const CHECK: Duration = Duration::from_secs(1);

/// Plays until it is dropped.
pub struct Speaker {
    _end: Sender<()>,
}

impl Speaker {
    pub fn start(screen: Arc<Screen>) -> Self {
        let (end, ended) = mpsc::channel::<()>();
        let work = move || {
            let mut has_warned = false;
            loop {
                let is_lost = Arc::new(AtomicBool::new(false));
                let playing = system::play(&screen, &is_lost);
                if let Err(err) = &playing {
                    // Computers without a loudspeaker would fill the log.
                    if !std::mem::replace(&mut has_warned, true) {
                        warn!("the sound of a screen cannot be played: {err:#}");
                    }
                    is_lost.store(true, Ordering::Relaxed);
                }
                loop {
                    match ended.recv_timeout(CHECK) {
                        Err(RecvTimeoutError::Timeout) if is_lost.load(Ordering::Relaxed) => break,
                        Err(RecvTimeoutError::Timeout) | Ok(()) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        };
        let thread = thread::Builder::new().name("speaker".to_owned());
        if let Err(err) = thread.spawn(work) {
            warn!("the sound of a screen cannot be played: {err}");
        }
        Self { _end: end }
    }
}

#[cfg(windows)]
mod system {
    use anyhow::{Context as _, Result, bail};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{Device, ErrorKind, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

    use super::{Arc, AtomicBool, Ordering, Sample, Screen};

    pub fn play(screen: &Arc<Screen>, is_lost: &Arc<AtomicBool>) -> Result<Stream> {
        let device = cpal::default_host().default_output_device();
        let device = device.context("there is no loudspeaker")?;
        let known = device.default_output_config()?;
        let format = known.sample_format();
        let config = StreamConfig::from(known);
        let stream = match format {
            SampleFormat::F32 => open::<f32>(&device, config, screen, is_lost),
            SampleFormat::I16 => open::<i16>(&device, config, screen, is_lost),
            SampleFormat::I32 => open::<i32>(&device, config, screen, is_lost),
            other => bail!("the loudspeaker wants {other}"),
        }?;
        stream.play()?;
        Ok(stream)
    }

    fn open<T: SizedSample + FromSample<i16>>(
        device: &Device,
        config: StreamConfig,
        screen: &Arc<Screen>,
        is_lost: &Arc<AtomicBool>,
    ) -> Result<Stream> {
        let (screen, is_lost) = (Arc::clone(screen), Arc::clone(is_lost));
        let (rate, channels) = (config.sample_rate, usize::from(config.channels.max(1)));
        let mut samples = Vec::new();
        let fill = move |output: &mut [T], _: &cpal::OutputCallbackInfo| {
            samples.resize(output.len() / channels, Sample::default());
            screen.sound.play(rate, &mut samples);
            for (output, sample) in output.chunks_mut(channels).zip(&samples) {
                let silence = [0; 2];
                // Two loudspeakers of many are enough, and one gets both sides.
                let sides = match channels {
                    1 => [sample[0] / 2 + sample[1] / 2, 0],
                    _ => *sample,
                };
                let sides = sides.iter().chain(silence.iter().cycle());
                for (output, side) in output.iter_mut().zip(sides) {
                    *output = T::from_sample(*side);
                }
            }
        };
        let fail = move |err: cpal::Error| {
            if !matches!(err.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied) {
                is_lost.store(true, Ordering::Relaxed);
            }
        };
        Ok(device.build_output_stream(config, fill, fail, None)?)
    }
}

#[cfg(target_os = "linux")]
mod system {
    use anyhow::Result;
    use iced::futures::executor::block_on;
    use pulseaudio::{AsPlaybackSource, Client, PlaybackStream, protocol};

    use super::{Arc, AtomicBool, Ordering, Sample, Screen};

    const RATE: u32 = 48_000;
    const SAMPLE_BYTES: u32 = 4;

    /// PipeWire understands this as well.
    pub fn play(
        screen: &Arc<Screen>,
        is_lost: &Arc<AtomicBool>,
    ) -> Result<(Client, PlaybackStream)> {
        let params = protocol::PlaybackStreamParams {
            sample_spec: protocol::SampleSpec {
                format: protocol::SampleFormat::S16Le,
                channels: 2,
                sample_rate: RATE,
            },
            channel_map: protocol::ChannelMap::stereo(),
            cvolume: Some(protocol::ChannelVolume::norm(2)),
            sink_name: Some(protocol::DEFAULT_SINK.to_owned()),
            buffer_attr: protocol::stream::BufferAttr {
                // 50 milliseconds, because more could be noticed.
                target_length: RATE / 20 * SAMPLE_BYTES,
                ..Default::default()
            },
            ..Default::default()
        };
        let screen = Arc::clone(screen);
        let end = End(Arc::clone(is_lost));
        let mut samples = Vec::new();
        let fill = move |output: &mut [u8]| {
            let _until = &end;
            let (output, _) = output.as_chunks_mut::<4>();
            samples.resize(output.len(), Sample::default());
            screen.sound.play(RATE, &mut samples);
            for (output, [left, right]) in output.iter_mut().zip(&samples) {
                let ([a, b], [c, d]) = (left.to_le_bytes(), right.to_le_bytes());
                *output = [a, b, c, d];
            }
            // It would be the end if there was nothing, so silence is played as well.
            output.len() * 4
        };
        let client = Client::from_env(c"WhiteR VE")?;
        let stream = client.create_playback_stream(params, fill.as_playback_source());
        let stream = block_on(stream)?;
        Ok((client, stream))
    }

    /// The source is dropped when the connection has ended.
    struct End(Arc<AtomicBool>);

    impl Drop for End {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
}
