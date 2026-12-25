//! The client against a real RDP server, named by `WHITER_TEST_RDP=user:password@host:port`. The
//! server needs network level authentication, and a field in the middle of its screen that
//! shows what is typed.

use std::time::Duration;

use whiter_console::{
    Buttons, ConsoleError, RdpTarget, Scancode, ScreenInput, ScreenPhase, ScreenSession, open_rdp,
};

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;

fn run(test: impl Future<Output = TestResult>) -> TestResult {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async { tokio::time::timeout(Duration::from_secs(50), test).await? })
}

fn target() -> Result<RdpTarget, TestError> {
    let text = std::env::var("WHITER_TEST_RDP")?;
    let (user, server) = text.rsplit_once('@').ok_or("no server")?;
    let (username, password) = user.split_once(':').ok_or("no password")?;
    let (host, port) = server.rsplit_once(':').ok_or("no port")?;
    Ok(RdpTarget {
        host: host.to_owned(),
        port: port.parse()?,
        username: username.to_owned(),
        password: password.to_owned().into(),
        domain: None,
        width: 1280,
        height: 800,
        certificate: None,
        tunnel: None,
    })
}

/// How the session ends, which it has to do on its own.
async fn end(session: &ScreenSession) -> Result<Option<String>, TestError> {
    let mut states = session.screen.watch();
    let state = states
        .wait_for(|state| matches!(state.phase, ScreenPhase::Ended(_)))
        .await?;
    match &state.phase {
        ScreenPhase::Ended(reason) => Ok(reason.clone()),
        _ => Ok(None),
    }
}

fn pixels(session: &ScreenSession) -> Vec<u8> {
    session
        .screen
        .with_picture(|picture| picture.pixels().to_vec())
}

/// Waits until nothing has been drawn for a moment.
async fn settled(session: &ScreenSession) -> Vec<u8> {
    let mut last = pixels(session);
    loop {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let next = pixels(session);
        if next == last {
            return next;
        }
        last = next;
    }
}

#[test]
#[ignore = "needs an RDP server"]
fn a_real_server_is_shown_and_controlled() -> TestResult {
    run(async {
        let mut target = target()?;
        // Whoever connects has to know the server, and nothing is sent to another one.
        let Err(ConsoleError::UnknownCertificate { fingerprint, .. }) =
            open_rdp(target.clone()).await
        else {
            return Err("an unknown certificate was accepted".into());
        };
        target.certificate = Some("00".repeat(32));
        let refused = end(&open_rdp(target.clone()).await?).await?;
        assert!(refused.is_some());

        target.certificate = Some(fingerprint);
        let mut stranger = target.clone();
        stranger.password = "wrong".to_owned().into();
        let refused = end(&open_rdp(stranger).await?).await?;
        assert!(refused.is_some());

        let session = open_rdp(target).await?;
        let mut states = session.screen.watch();
        let state = states
            .wait_for(|state| state.phase != ScreenPhase::Connecting)
            .await?
            .clone();
        assert_eq!(state.phase, ScreenPhase::Live);
        let (width, height) = session
            .screen
            .with_picture(|picture| (picture.width(), picture.height()));
        assert!(width > 0 && height > 0);
        let start = settled(&session).await;
        assert!(
            start
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel.iter().take(3).any(|value| *value != 0))
        );

        let pointer = |left| ScreenInput::Pointer {
            x: u16::try_from(width / 2).unwrap_or(0),
            y: u16::try_from(height / 2).unwrap_or(0),
            buttons: Buttons {
                left,
                ..Buttons::default()
            },
        };
        session.send(pointer(false));
        session.send(pointer(true));
        session.send(pointer(false));
        let before = settled(&session).await;
        // `whiter`
        for code in [0x11, 0x23, 0x17, 0x14, 0x12, 0x13] {
            session.press(&[Scancode::new(code)]);
        }
        assert_ne!(settled(&session).await, before);
        Ok(())
    })
}
