//! Remote desktop of a guest, for Windows and for xrdp or GNOME on Linux. The connection goes
//! directly to the address of the guest.

mod media;

use std::sync::Arc;
use std::time::Duration;

use ironrdp_cliprdr::CliprdrClient;
use ironrdp_connector::connection_activation::ConnectionActivationState;
use ironrdp_connector::sspi::generator::NetworkRequest;
use ironrdp_connector::{
    AudioPlaybackMode, ClientConnector, ConnectionResult, ConnectorResult, Credentials,
    DesktopSize, ServerName,
};
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_displaycontrol::pdu::MonitorLayoutEntry;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_input::{Database, MouseButton, MousePosition, Operation, WheelRotations};
use ironrdp_pdu::gcc::{ConnectionType, KeyboardType, RdpVersion};
use ironrdp_pdu::rdp::capability_sets::{MajorPlatformType, RailSupportLevel};
use ironrdp_pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite as _, NetworkClient, TokioFramed, single_sequence_step};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tracing::debug;
use whiter_client::{SeenCertificate, Tunnel, connect_tcp, is_pin_mismatch, pinned_tls_config};
use zeroize::Zeroizing;

use self::media::Media;
use crate::ConsoleError;
use crate::screen::{Area, Buttons, Inputs, Screen, ScreenInput, ScreenPhase, ScreenSession};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// One step of a mouse wheel.
const WHEEL_STEP: i16 = 120;

/// Where to log in and as whom.
#[derive(Clone)]
pub struct RdpTarget {
    /// Address or name of the guest, which can be a name in a tailnet.
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Zeroizing<String>,
    pub domain: Option<String>,
    pub width: u16,
    pub height: u16,
    /// SHA-256 fingerprint of the certificate of the guest. Guests make their own, so that
    /// someone has to accept it once. Nothing is sent to a guest with another one.
    pub certificate: Option<String>,
    /// Used if the guest is on its other side.
    pub tunnel: Option<Tunnel>,
}

/// Fails with [`ConsoleError::UnknownCertificate`] if the target names no certificate. This is
/// the only failure that is not in the state of the screen.
pub async fn open_rdp(target: RdpTarget) -> Result<ScreenSession, ConsoleError> {
    let target = Arc::new(target);
    let known = match &target.certificate {
        Some(known) => known.clone(),
        None => {
            let fingerprint = within(ask_certificate(Arc::clone(&target))).await?;
            return Err(ConsoleError::UnknownCertificate {
                host: target.host.clone(),
                fingerprint,
            });
        }
    };
    Ok(ScreenSession::start(|screen, inputs| async move {
        // Decoding would keep a thread from everything else that waits for it. It ends together
        // with the inputs.
        let runtime = Handle::current();
        let session = tokio::task::spawn_blocking(move || {
            runtime.block_on(async move {
                let media = Media::new(Arc::clone(&screen));
                let connecting = Box::pin(connect(target, known, &media));
                let (connected, framed) = within(connecting).await?;
                Box::pin(Session::new(screen, media, connected, framed).run(inputs)).await
            })
        });
        session
            .await
            .map_err(|err| ConsoleError::Protocol(err.to_string()))?
    }))
}

async fn within<T>(work: impl Future<Output = Result<T, ConsoleError>>) -> Result<T, ConsoleError> {
    let result = tokio::time::timeout(HANDSHAKE_TIMEOUT, work).await;
    result.map_err(|_| ConsoleError::Refused("the guest does not answer".to_owned()))?
}

type Secure = TokioFramed<TlsStream<TcpStream>>;

/// Guests are never in the domain of a Kerberos server that this program could ask.
struct NoKerberos;

impl NetworkClient for NoKerberos {
    async fn send(&mut self, _request: &NetworkRequest) -> ConnectorResult<Vec<u8>> {
        Err(ironrdp_connector::general_err!(
            "a login with Kerberos is not supported"
        ))
    }
}

fn protocol(err: impl std::error::Error) -> ConsoleError {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !message.contains(&cause_text) {
            message = format!("{message}: {cause_text}");
        }
        source = cause.source();
    }
    ConsoleError::Refused(message)
}

fn tls(err: impl std::fmt::Display) -> ConsoleError {
    ConsoleError::Protocol(err.to_string())
}

/// Negotiates until both sides are ready for TLS.
async fn negotiate(
    target: Arc<RdpTarget>,
    media: &Media,
) -> Result<(ClientConnector, ironrdp_tokio::ShouldUpgrade, TcpStream), ConsoleError> {
    let stream = connect_tcp(target.tunnel.as_ref(), &target.host, target.port).await?;
    let _ = stream.set_nodelay(true);
    let address = stream.local_addr()?;
    let channels =
        DrdynvcClient::new().with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new())));
    let mut connector = ClientConnector::new(settings(&target), address)
        .with_static_channel(channels)
        .with_static_channel(media.clipboard())
        .with_static_channel(media.sound());
    let mut framed = TokioFramed::new(stream);
    let upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector)
        .await
        .map_err(protocol)?;
    Ok((connector, upgrade, framed.into_inner_no_leftover()))
}

fn server_name(host: &str) -> Result<rustls::pki_types::ServerName<'static>, ConsoleError> {
    // Certificates of guests are recognized by their fingerprint, whatever they are called.
    let name = host.trim_end_matches('.').to_owned();
    rustls::pki_types::ServerName::try_from(name).map_err(tls)
}

async fn ask_certificate(target: Arc<RdpTarget>) -> Result<String, ConsoleError> {
    let (_, _, stream) = negotiate(Arc::clone(&target), &Media::default()).await?;
    let (config, seen) = SeenCertificate::record().map_err(tls)?;
    let handshake = TlsConnector::from(Arc::new(config))
        .connect(server_name(&target.host)?, stream)
        .await;
    match (seen.fingerprint(), handshake) {
        (Some(fingerprint), _) => Ok(fingerprint),
        (None, Err(err)) => Err(err.into()),
        (None, Ok(_)) => Err(ConsoleError::Protocol("no certificate".to_owned())),
    }
}

async fn connect(
    target: Arc<RdpTarget>,
    known: String,
    media: &Media,
) -> Result<(ConnectionResult, Secure), ConsoleError> {
    let (mut connector, upgrade, stream) = negotiate(Arc::clone(&target), media).await?;
    let config = pinned_tls_config(&known).map_err(tls)?;
    let stream = TlsConnector::from(Arc::new(config))
        .connect(server_name(&target.host)?, stream)
        .await
        .map_err(|err| {
            if is_pin_mismatch(&err) {
                ConsoleError::ChangedCertificate(target.host.clone())
            } else {
                err.into()
            }
        })?;
    let certificate = stream.get_ref().1.peer_certificates();
    let certificate = certificate.and_then(<[_]>::first);
    let certificate = certificate.ok_or_else(|| tls("no certificate"))?;
    let (_, certificate) = x509_parser::parse_x509_certificate(certificate).map_err(tls)?;
    let key = certificate.public_key().subject_public_key.data.to_vec();

    let upgraded = ironrdp_tokio::mark_as_upgraded(upgrade, &mut connector);
    let mut framed = TokioFramed::new(stream);
    let outcome = ironrdp_tokio::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut NoKerberos,
        ServerName::new(target.host.clone()),
        key,
        None,
    )
    .await
    .map_err(protocol)?;
    let connected = outcome.into_connected().map_err(protocol)?;
    Ok((connected, framed))
}

#[allow(deprecated, reason = "the structure has no default values")]
fn settings(target: &RdpTarget) -> ironrdp_connector::Config {
    let (width, height) = fitting(target.width, target.height);
    ironrdp_connector::Config {
        credentials: Credentials::UsernamePassword {
            username: target.username.clone(),
            password: target.password.to_string(),
        },
        domain: target.domain.clone(),
        // xrdp only knows the plain login screen. The password is safe there as well, because
        // the certificate was checked before.
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        // That of the user in the guest.
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        connection_type: ConnectionType::Lan,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: DesktopSize { width, height },
        monitor_layout: None,
        monitor_extended_layout: None,
        bitmap: None,
        client_build: 0,
        client_name: "whiter".to_owned(),
        client_dir: String::new(),
        platform: MajorPlatformType::UNSPECIFIED,
        enable_server_pointer: true,
        pointer_software_rendering: true,
        request_data: None,
        autologon: true,
        enable_audio_playback: false,
        enable_audio_capture: false,
        redirect_multiple_audio_devices: false,
        audio_playback_mode: Some(AudioPlaybackMode::Client),
        compression_type: None,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
        rdp_version: RdpVersion::V5_PLUS,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        relative_mouse_input: false,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        dynamic_time_zone: None,
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
    }
}

/// The protocol has limits, and wants an even width.
fn fitting(width: u16, height: u16) -> (u16, u16) {
    let (width, height) =
        MonitorLayoutEntry::adjust_display_size(u32::from(width), u32::from(height));
    let short = |size: u32| u16::try_from(size).unwrap_or(1024);
    (short(width), short(height))
}

struct Session {
    screen: Arc<Screen>,
    media: Media,
    framed: Secure,
    stage: ActiveStage,
    image: DecodedImage,
    activation: ironrdp_connector::connection_activation::ConnectionActivationFactory,
    keys: Database,
    buttons: Buttons,
}

impl Session {
    fn new(screen: Arc<Screen>, media: Media, connected: ConnectionResult, framed: Secure) -> Self {
        let DesktopSize { width, height } = connected.desktop_size;
        let stage = ActiveStageBuilder {
            static_channels: connected.static_channels,
            user_channel_id: connected.user_channel_id,
            io_channel_id: connected.io_channel_id,
            message_channel_id: connected.message_channel_id,
            share_id: connected.share_id,
            compression_type: connected.compression_type,
            enable_server_pointer: connected.enable_server_pointer,
            pointer_software_rendering: connected.pointer_software_rendering,
        };
        Self {
            screen,
            media,
            framed,
            stage: stage.build(),
            image: DecodedImage::new(PixelFormat::RgbA32, width, height),
            activation: connected.activation_factory,
            keys: Database::new(),
            buttons: Buttons::default(),
        }
    }

    async fn run(mut self, mut inputs: Inputs) -> Result<(), ConsoleError> {
        self.resize_picture()?;
        loop {
            let mut outputs = tokio::select! {
                frame = self.framed.read_pdu() => {
                    let (action, payload) = match frame {
                        Ok(frame) => frame,
                        // Many servers just hang up.
                        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof
                            && self.screen.state().phase == ScreenPhase::Live => return Ok(()),
                        Err(err) => return Err(err.into()),
                    };
                    let received = self.framed.last_read_at();
                    let processed =
                        self.stage.process(&mut self.image, action, &payload, received);
                    processed.map_err(protocol)?
                }
                next = inputs.next() => match next {
                    Some(next) => self.translate(next)?,
                    None => return Ok(()),
                },
            };
            outputs.extend(self.exchange_texts()?);
            let mut has_drawn = false;
            for output in outputs {
                match output {
                    ActiveStageOutput::ResponseFrame(frame) => {
                        self.framed.write_all(&frame).await?;
                    }
                    ActiveStageOutput::GraphicsUpdate(area) => {
                        let area = Area {
                            x: area.left.into(),
                            y: area.top.into(),
                            width: usize::from(area.right.saturating_sub(area.left)) + 1,
                            height: usize::from(area.bottom.saturating_sub(area.top)) + 1,
                        };
                        self.copy(area)?;
                        has_drawn = true;
                    }
                    ActiveStageOutput::Terminate(reason) => {
                        debug!(%reason, "the remote desktop has ended");
                        return Ok(());
                    }
                    ActiveStageOutput::DeactivateAll => {
                        self.reactivate().await?;
                        has_drawn = true;
                    }
                    _ => {}
                }
            }
            if has_drawn {
                self.screen.show();
            }
        }
    }

    /// Continues with the clipboard, if the guest has one.
    fn exchange_texts(&mut self) -> Result<Vec<ActiveStageOutput>, ConsoleError> {
        let Some(channel) = self.stage.get_svc_processor_mut::<CliprdrClient>() else {
            return Ok(Vec::new());
        };
        let answers = self.media.answers(channel).map_err(protocol)?;
        let frames = answers.into_iter().map(|answer| {
            let frame = self.stage.process_svc_processor_messages(answer);
            frame
                .map(ActiveStageOutput::ResponseFrame)
                .map_err(protocol)
        });
        frames.collect()
    }

    fn resize_picture(&self) -> Result<(), ConsoleError> {
        let (width, height) = (self.image.width().into(), self.image.height().into());
        self.screen
            .with_picture(|picture| picture.resize(width, height))
    }

    fn copy(&self, area: Area) -> Result<(), ConsoleError> {
        let stride = self.image.stride();
        let start = area.y * stride + area.x * self.image.bytes_per_pixel();
        let source = self.image.data().get(start..).unwrap_or_default();
        self.screen
            .with_picture(|picture| picture.draw(area, source, stride))
    }

    /// The server begins again after it has changed the size of the desktop.
    async fn reactivate(&mut self) -> Result<(), ConsoleError> {
        let mut sequence = self.activation.create();
        let mut buffer = ironrdp_pdu::WriteBuf::new();
        loop {
            within(async {
                single_sequence_step(&mut self.framed, &mut sequence, &mut buffer)
                    .await
                    .map_err(protocol)
            })
            .await?;
            if let ConnectionActivationState::Finalized {
                desktop_size,
                share_id,
                static_channel_chunk_size,
                enable_server_pointer,
                pointer_software_rendering,
                ..
            } = sequence.connection_activation_state()
            {
                let DesktopSize { width, height } = desktop_size;
                self.image = DecodedImage::new(PixelFormat::RgbA32, width, height);
                let is_valid = self.stage.reactivate(
                    sequence.io_channel_id(),
                    sequence.user_channel_id(),
                    share_id,
                    enable_server_pointer,
                    pointer_software_rendering,
                    static_channel_chunk_size,
                );
                if !is_valid {
                    return Err(ConsoleError::Protocol("wrong size of channels".to_owned()));
                }
                return self.resize_picture();
            }
        }
    }

    fn translate(
        &mut self,
        inputs: Vec<ScreenInput>,
    ) -> Result<Vec<ActiveStageOutput>, ConsoleError> {
        let mut operations = Vec::new();
        let mut outputs = Vec::new();
        for input in inputs {
            match input {
                ScreenInput::Pointer { x, y, buttons } => {
                    operations.push(Operation::MouseMove(MousePosition { x, y }));
                    let before = std::mem::replace(&mut self.buttons, buttons);
                    for (button, was, is) in [
                        (MouseButton::Left, before.left, buttons.left),
                        (MouseButton::Middle, before.middle, buttons.middle),
                        (MouseButton::Right, before.right, buttons.right),
                    ] {
                        match (was, is) {
                            (false, true) => {
                                operations.push(Operation::MouseButtonPressed(button));
                            }
                            (true, false) => {
                                operations.push(Operation::MouseButtonReleased(button));
                            }
                            _ => {}
                        }
                    }
                }
                ScreenInput::Wheel {
                    horizontal,
                    vertical,
                } => {
                    for (is_vertical, steps) in [(true, vertical), (false, horizontal)] {
                        if steps != 0 {
                            operations.push(Operation::WheelRotations(WheelRotations {
                                is_vertical,
                                rotation_units: i16::from(steps.signum()) * WHEEL_STEP,
                            }));
                        }
                    }
                }
                ScreenInput::Key { scancode, pressed } => {
                    let code = ironrdp_input::Scancode::from_u8(scancode.extended, scancode.code);
                    operations.push(if pressed {
                        Operation::KeyPressed(code)
                    } else {
                        Operation::KeyReleased(code)
                    });
                }
                ScreenInput::Clipboard(text) => self.media.copy(text),
                ScreenInput::Sound(wanted) => self.media.listen(wanted),
                ScreenInput::Resize { width, height } => {
                    let (width, height) = fitting(width, height);
                    let is_new = (width, height) != (self.image.width(), self.image.height());
                    let request = is_new
                        .then(|| {
                            self.stage
                                .encode_resize(width.into(), height.into(), None, None)
                        })
                        .flatten();
                    if let Some(request) = request {
                        outputs.push(ActiveStageOutput::ResponseFrame(request.map_err(protocol)?));
                    }
                }
            }
        }
        let events = self.keys.apply(operations);
        let processed = self.stage.process_fastpath_input(&mut self.image, &events);
        outputs.extend(processed.map_err(protocol)?);
        Ok(outputs)
    }
}
