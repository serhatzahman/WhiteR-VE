//! Sound and clipboard of a remote desktop.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
    FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
    OwnedFormatDataResponse,
};
use ironrdp_cliprdr::{Client, CliprdrClient, CliprdrSvcMessages};
use ironrdp_core::impl_as_any;
use ironrdp_pdu::PduResult;
use ironrdp_rdpsnd::client::{Rdpsnd, RdpsndClientHandler};
use ironrdp_rdpsnd::pdu::{AudioFormat, PitchPdu, VolumePdu, WaveFormat};

use crate::clipboard::{MOST_BYTES, readable};
use crate::screen::Screen;
use crate::sound::stereo;

const TEXT: ClipboardFormatId = ClipboardFormatId::CF_UNICODETEXT;

/// What the guest has asked for while a message was read.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    /// What can be pasted from here, which begins the exchange.
    Offer,
    /// The same, after something else was copied here.
    OfferAgain,
    /// It has a new text.
    Fetch,
    Give(ClipboardFormatId),
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Belongs to the channels of a connection as well as to the connection itself.
#[derive(Debug, Clone, Default)]
pub(super) struct Media {
    screen: Arc<Screen>,
    is_audible: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<Request>>>,
    /// Copied here last.
    text: Arc<Mutex<Option<String>>>,
}

impl Media {
    pub(super) fn new(screen: Arc<Screen>) -> Self {
        Self {
            screen,
            ..Self::default()
        }
    }

    pub(super) fn sound(&self) -> Rdpsnd {
        let format = |rate: u32| AudioFormat {
            format: WaveFormat::PCM,
            n_channels: 2,
            n_samples_per_sec: rate,
            n_avg_bytes_per_sec: rate * 4,
            n_block_align: 4,
            bits_per_sample: 16,
            data: None,
        };
        Rdpsnd::new(Box::new(Loudspeaker {
            media: self.clone(),
            formats: [48_000, 44_100, 22_050].map(format),
        }))
    }

    pub(super) fn clipboard(&self) -> CliprdrClient {
        CliprdrClient::new(Box::new(Exchange(self.clone())))
    }

    pub(super) fn listen(&self, wanted: bool) {
        self.is_audible.store(wanted, Ordering::Relaxed);
        if !wanted {
            self.screen.sound.clear();
        }
    }

    /// Remembers a text that was copied here, until the guest wants it.
    pub(super) fn copy(&self, text: String) {
        if !text.is_empty() && text.len() <= MOST_BYTES {
            *lock(&self.text) = Some(text);
            self.push(Request::OfferAgain);
        }
    }

    fn push(&self, request: Request) {
        lock(&self.requests).push(request);
    }

    /// Answers everything that the guest has asked for.
    pub(super) fn answers(
        &self,
        channel: &mut CliprdrClient,
    ) -> PduResult<Vec<CliprdrSvcMessages<Client>>> {
        let mut requests = std::mem::take(&mut *lock(&self.requests));
        // Only the guest can begin.
        let is_ready = channel.is_ready();
        requests.retain(|request| is_ready || *request == Request::Offer);
        let text = lock(&self.text).clone();
        let answers = requests.into_iter().map(|request| match request {
            Request::Offer | Request::OfferAgain => {
                let formats = text.iter().map(|_| ClipboardFormat::new(TEXT));
                channel.initiate_copy(&formats.collect::<Vec<_>>())
            }
            Request::Fetch => channel.initiate_paste(TEXT),
            Request::Give(format) => {
                let text = text.as_ref().filter(|_| format == TEXT);
                channel.submit_format_data(match text {
                    Some(text) => {
                        let text = readable(text.as_bytes()).replace('\n', "\r\n");
                        OwnedFormatDataResponse::new_unicode_string(&text)
                    }
                    None => OwnedFormatDataResponse::new_error(),
                })
            }
        });
        answers.collect()
    }
}

#[derive(Debug)]
struct Loudspeaker {
    media: Media,
    formats: [AudioFormat; 3],
}

impl RdpsndClientHandler for Loudspeaker {
    fn get_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn wave(&mut self, format: &AudioFormat, _time: u32, content: Cow<'_, [u8]>) {
        if self.media.is_audible.load(Ordering::Relaxed) {
            let sound = &self.media.screen.sound;
            sound.add(format.n_samples_per_sec, stereo(&content));
        }
    }

    fn set_volume(&mut self, _volume: VolumePdu) {}

    fn set_pitch(&mut self, _pitch: PitchPdu) {}

    fn close(&mut self) {
        self.media.screen.sound.flush();
    }
}

/// Exchanges texts, but no files.
#[derive(Debug)]
struct Exchange(Media);

impl_as_any!(Exchange);

impl CliprdrBackend for Exchange {
    fn max_message_size(&self) -> Option<usize> {
        Some(4 * MOST_BYTES)
    }

    fn temporary_directory(&self) -> &str {
        ""
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    fn on_ready(&mut self) {}

    fn on_request_format_list(&mut self) {
        self.0.push(Request::Offer);
    }

    fn on_process_negotiated_capabilities(&mut self, _known: ClipboardGeneralCapabilityFlags) {}

    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        if formats.iter().any(|format| format.id == TEXT) {
            self.0.push(Request::Fetch);
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        self.0.push(Request::Give(request.format));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() {
            return;
        }
        if let Ok(text) = response.to_unicode_string() {
            self.0.screen.copy_text(&readable(text.as_bytes()));
        }
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _id: LockDataId) {}

    fn on_unlock(&mut self, _id: LockDataId) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_of_the_guest_are_fetched_and_shown() {
        let media = Media::default();
        let mut exchange = Exchange(media.clone());
        exchange.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_DIB)]);
        exchange.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
        assert_eq!(*lock(&media.requests), [Request::Fetch]);
        exchange.on_format_data_response(FormatDataResponse::new_unicode_string("çay\r\n"));
        assert_eq!(media.screen.state().clipboard.as_deref(), Some("çay\n"));
        exchange.on_format_data_response(FormatDataResponse::new_error());
        assert_eq!(media.screen.state().clipboard.as_deref(), Some("çay\n"));
    }

    #[test]
    fn nothing_is_kept_while_nobody_listens() {
        let media = Media::default();
        let mut loudspeaker = Loudspeaker {
            media: media.clone(),
            formats: [48_000, 44_100, 22_050].map(|rate| AudioFormat {
                format: WaveFormat::PCM,
                n_channels: 2,
                n_samples_per_sec: rate,
                n_avg_bytes_per_sec: rate * 4,
                n_block_align: 4,
                bits_per_sample: 16,
                data: None,
            }),
        };
        let format = loudspeaker.formats[1].clone();
        let block = vec![1; 44_100 * 4 / 10];
        loudspeaker.wave(&format, 0, block.as_slice().into());
        assert!(!media.screen.sound.play(44_100, &mut [[0; 2]]));
        media.listen(true);
        loudspeaker.wave(&format, 0, block.as_slice().into());
        assert!(media.screen.sound.play(44_100, &mut [[0; 2]]));
        media.listen(false);
        assert!(!media.screen.sound.play(44_100, &mut [[0; 2]]));
    }
}
