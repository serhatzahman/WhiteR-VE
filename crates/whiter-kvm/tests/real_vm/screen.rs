//! The screen and the serial console, through the same client as in the applications.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use whiter_console::{Scancode, ScreenInput, ScreenPhase, open_rfb};
use whiter_core::{CoreError, HypervisorBackend, TerminalInput, TerminalRequest, TerminalSession};

use crate::{Host, TestResult, cirros, provisioning, run};

/// What the API and its client do over a network.
fn bridge(session: TerminalSession) -> DuplexStream {
    let (near, far) = tokio::io::duplex(1024 * 1024);
    let TerminalSession { input, mut output } = session;
    let (mut reader, mut writer) = tokio::io::split(far);
    tokio::spawn(async move {
        while let Some(data) = output.recv().await {
            if writer.write_all(&data).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    tokio::spawn(async move {
        let mut buffer = vec![0; 4096];
        while let Ok(count @ 1..) = reader.read(&mut buffer).await {
            let data = buffer.get(..count).unwrap_or_default().to_vec();
            if input.send(TerminalInput::Data(data)).await.is_err() {
                break;
            }
        }
    });
    near
}

#[test]
#[ignore = "needs KVM"]
fn screen_and_serial_console_belong_to_the_guest() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let vm = cirros(100);
        kvm.define_workload(&vm).await?;
        assert!(kvm.open_display(100, vm.id).await.is_err());
        kvm.provision_workload(100, vm.id, Some(&provisioning()))
            .await?;
        kvm.start_workload(100, vm.id).await?;

        let request = TerminalRequest {
            service: None,
            cols: 80,
            rows: 24,
        };
        let serial = kvm.open_terminal(100, vm.id, &request).await?;
        assert!(matches!(
            kvm.open_terminal(100, vm.id, &request).await,
            Err(CoreError::Conflict(_))
        ));
        let mut console = crate::Console {
            stream: Box::pin(bridge(serial)),
            seen: String::new(),
        };
        console.login().await?;

        let screen = open_rfb(bridge(kvm.open_display(100, vm.id).await?));
        let mut state = screen.screen.watch();
        // QEMU begins with a black picture until it looks at the memory of the graphics card.
        let live = state.wait_for(|state| {
            assert!(!matches!(state.phase, ScreenPhase::Ended(_)), "{state:?}");
            screen.screen.with_picture(|picture| {
                let (pixels, _) = picture.pixels().as_chunks::<4>();
                pixels.iter().any(|pixel| *pixel != [0, 0, 0, 255])
            })
        });
        let live = tokio::time::timeout(Duration::from_secs(10), live).await??;
        assert_eq!(live.phase, ScreenPhase::Live);
        drop(live);
        if let Some(path) = std::env::var_os("WHITER_TEST_SCREENSHOT") {
            let content = screen.screen.with_picture(|picture| {
                let head = format!("P6 {} {} 255\n", picture.width(), picture.height());
                let (pixels, _) = picture.pixels().as_chunks::<4>();
                let colors = pixels
                    .iter()
                    .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]]);
                head.into_bytes()
                    .into_iter()
                    .chain(colors)
                    .collect::<Vec<u8>>()
            });
            std::fs::write(path, content)?;
        }

        // "ready" on the login screen, with the layout of the guest.
        let before = screen.screen.state().revision;
        screen.send(ScreenInput::Pointer {
            x: 10,
            y: 10,
            buttons: whiter_console::Buttons::default(),
        });
        for code in [0x13, 0x12, 0x1e, 0x20, 0x15] {
            screen.press(&[Scancode::new(code)]);
        }
        let drawn = state.wait_for(|state| state.revision > before);
        tokio::time::timeout(Duration::from_secs(10), drawn).await??;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let shown = console.shell("sudo cat /dev/vcs1").await?;
        assert!(shown.contains("login: ready"), "{shown}");

        drop(console);
        tokio::time::sleep(Duration::from_millis(200)).await;
        kvm.open_terminal(100, vm.id, &request).await?;
        kvm.stop_workload(100, vm.id, whiter_core::StopMode::Force, 1)
            .await?;
        let ended = state.wait_for(|state| matches!(state.phase, ScreenPhase::Ended(_)));
        let ended = tokio::time::timeout(Duration::from_secs(10), ended).await??;
        assert_eq!(ended.phase, ScreenPhase::Ended(None));
        Ok(())
    })
}
