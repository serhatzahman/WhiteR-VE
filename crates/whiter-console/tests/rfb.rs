//! The client against a server that is written down byte by byte.

use std::io::Write;
use std::time::Duration;

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use whiter_console::{
    Buttons, Scancode, ScreenInput, ScreenPhase, ScreenSession, ScreenState, open_rfb,
};

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;

fn run(test: impl Future<Output = TestResult>) -> TestResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async { tokio::time::timeout(Duration::from_secs(20), test).await? })
}

struct Server(DuplexStream);

impl Server {
    /// With a screen of 70 x 2 pixels.
    async fn accept(mut stream: DuplexStream) -> Result<Self, TestError> {
        stream.write_all(b"RFB 003.008\n").await?;
        let mut version = [0; 12];
        stream.read_exact(&mut version).await?;
        stream.write_all(&[1, 1]).await?;
        assert_eq!(stream.read_u8().await?, 1);
        stream.write_all(&[0; 4]).await?;
        assert_eq!(stream.read_u8().await?, 1);
        stream.write_all(&[0, 70, 0, 2]).await?;
        stream.write_all(&[0; 16]).await?;
        stream.write_all(b"\0\0\0\x02vm").await?;
        let mut setup = [0; 20 + 4 + 8 * 4];
        stream.read_exact(&mut setup).await?;
        let mut server = Self(stream);
        server.expect(&[3, 0, 0, 0, 0, 0, 0, 70, 0, 2]).await?;
        Ok(server)
    }

    async fn expect(&mut self, message: &[u8]) -> TestResult {
        let mut received = vec![0; message.len()];
        self.0.read_exact(&mut received).await?;
        assert_eq!(received, message);
        Ok(())
    }

    async fn send(&mut self, parts: &[&[u8]]) -> TestResult {
        self.0.write_all(&parts.concat()).await?;
        Ok(())
    }
}

/// One rectangle: position, size, and encoding.
fn part(area: [u16; 4], encoding: i32) -> Vec<u8> {
    let head = area.iter().flat_map(|value| value.to_be_bytes());
    head.chain(encoding.to_be_bytes()).collect()
}

async fn wait(
    session: &ScreenSession,
    condition: impl Fn(&ScreenState) -> bool,
) -> Result<ScreenState, TestError> {
    Ok(session.screen.watch().wait_for(condition).await?.clone())
}

fn pixel(session: &ScreenSession, x: usize, y: usize) -> Vec<u8> {
    session.screen.with_picture(|picture| {
        let start = (y * picture.width() + x) * 4;
        let pixel = picture.pixels().get(start..start + 3);
        pixel.unwrap_or_default().to_vec()
    })
}

#[test]
fn every_kind_of_tile_is_drawn() -> TestResult {
    run(async {
        let (near, far) = tokio::io::duplex(65536);
        let session = open_rfb(near);
        let mut server = Server::accept(far).await?;

        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::fast());
        // The first tile has 64 x 2 pixels, the second one 6 x 2.
        let mut tiles = vec![1, 10, 20, 30];
        // Two colors, one bit for each pixel.
        tiles.extend([2, 1, 1, 1, 2, 2, 2, 0b0100_0000, 0b0000_0100]);
        zlib.write_all(&tiles)?;
        zlib.flush()?;
        let first = std::mem::take(zlib.get_mut());
        let length = u32::try_from(first.len())?.to_be_bytes();
        let head = part([0, 0, 70, 2], 16);
        server
            .send(&[&[0, 0, 0, 1], &head, &length, &first])
            .await?;
        wait(&session, |state| state.revision == 1).await?;
        assert_eq!(pixel(&session, 63, 1), [10, 20, 30]);
        assert_eq!(pixel(&session, 65, 0), [2, 2, 2]);
        assert_eq!(pixel(&session, 66, 0), [1, 1, 1]);
        assert_eq!(pixel(&session, 69, 1), [2, 2, 2]);
        server.expect(&[3, 1, 0, 0, 0, 0, 0, 70, 0, 2]).await?;

        // The next one continues the compressed stream: plain runs, and runs with a palette.
        let mut tiles = vec![128, 7, 7, 7, 99, 8, 8, 8, 27];
        tiles.extend([130, 5, 5, 5, 6, 6, 6, 0x80, 9, 1, 0]);
        zlib.write_all(&tiles)?;
        zlib.flush()?;
        let second = std::mem::take(zlib.get_mut());
        let length = u32::try_from(second.len())?.to_be_bytes();
        let raw = part([0, 0, 1, 1], 0);
        let copy = part([69, 1, 1, 1], 1);
        server
            .send(&[
                &[0, 0, 0, 3],
                &head,
                &length,
                &second,
                &raw,
                &[9, 9, 9, 0],
                &copy,
                &[0; 4],
            ])
            .await?;
        wait(&session, |state| state.revision == 2).await?;
        assert_eq!(pixel(&session, 0, 0), [9, 9, 9]);
        assert_eq!(pixel(&session, 35, 1), [7, 7, 7]);
        assert_eq!(pixel(&session, 36, 1), [8, 8, 8]);
        assert_eq!(pixel(&session, 67, 1), [5, 5, 5]);
        assert_eq!(pixel(&session, 68, 1), [6, 6, 6]);
        assert_eq!(pixel(&session, 69, 1), [9, 9, 9]);
        Ok(())
    })
}

#[test]
fn keys_and_buttons_reach_the_guest_and_sizes_change() -> TestResult {
    run(async {
        let (near, far) = tokio::io::duplex(65536);
        let session = open_rfb(near);
        let mut server = Server::accept(far).await?;
        session.send(ScreenInput::Resize {
            width: 800,
            height: 600,
        });
        // The server understands scancodes, and can change the size of its monitor 7.
        let layout = [part([0, 0, 70, 2], -308), vec![1, 0, 0, 0, 0, 0, 0, 7]].concat();
        let scancodes = part([0; 4], -258);
        server
            .send(&[&[0, 0, 0, 2], &scancodes, &layout, &[0; 12]])
            .await?;
        let wanted = [3, 32, 2, 88];
        let resize = [
            &[251, 0][..],
            &wanted,
            &[1, 0, 0, 0, 0, 7, 0, 0, 0, 0],
            &wanted,
            &[0; 4],
        ]
        .concat();
        let update = [3, 1, 0, 0, 0, 0, 0, 70, 0, 2];
        // Different parts of the client send them, so either one can be the first.
        let mut received = vec![0; resize.len() + update.len()];
        server.0.read_exact(&mut received).await?;
        let orders = [[&resize[..], &update], [&update, &resize]];
        assert!(
            orders.iter().any(|order| order.concat() == received),
            "{received:?}"
        );

        session.press(&[Scancode::extended(0x1d)]);
        let key = |pressed| [255, 0, 0, pressed, 0, 0, 0, 0, 0, 0, 0, 0x9d];
        server.expect(&[key(1), key(0)].concat()).await?;
        session.send(ScreenInput::Pointer {
            x: 300,
            y: 2,
            buttons: Buttons {
                left: true,
                ..Buttons::default()
            },
        });
        session.send(ScreenInput::Wheel {
            horizontal: 0,
            vertical: -1,
        });
        let pointer = |mask| [5, mask, 1, 44, 0, 2];
        server
            .expect(&[pointer(1), pointer(0x11), pointer(1)].concat())
            .await?;

        let resized = part([0, 0, 100, 50], -223);
        server.send(&[&[0, 0, 0, 1], &resized]).await?;
        server.expect(&[3, 0, 0, 0, 0, 0, 0, 100, 0, 50]).await?;
        let size = session
            .screen
            .with_picture(|picture| (picture.width(), picture.height()));
        assert_eq!(size, (100, 50));

        drop(server);
        let end = wait(&session, |state| {
            matches!(state.phase, ScreenPhase::Ended(_))
        });
        assert_eq!(end.await?.phase, ScreenPhase::Ended(None));
        Ok(())
    })
}

#[test]
fn a_server_cannot_draw_outside_or_use_up_the_memory() -> TestResult {
    run(async {
        let huge = u32::MAX.to_be_bytes();
        let zrle = part([0, 0, 70, 2], 16);
        for attack in [
            part([69, 0, 2, 1], 0),
            [part([60, 0, 1, 1], 1), vec![0, 70, 0, 0]].concat(),
            [zrle.clone(), huge.to_vec()].concat(),
            [zrle, vec![0, 0, 0, 4, 1, 2, 3, 4]].concat(),
            part([0, 0, u16::MAX, u16::MAX], -223),
            part([0, 0, 1, 1], 77),
        ] {
            let (near, far) = tokio::io::duplex(65536);
            let session = open_rfb(near);
            let mut server = Server::accept(far).await?;
            server.send(&[&[0, 0, 0, 1], &attack]).await?;
            let end = wait(&session, |state| {
                matches!(state.phase, ScreenPhase::Ended(_))
            });
            assert!(
                matches!(end.await?.phase, ScreenPhase::Ended(Some(_))),
                "{attack:?}"
            );
        }
        Ok(())
    })
}

#[test]
fn sound_is_only_sent_while_someone_listens() -> TestResult {
    run(async {
        let (near, far) = tokio::io::duplex(65536);
        let session = open_rfb(near);
        let mut server = Server::accept(far).await?;
        let update = [3, 1, 0, 0, 0, 0, 0, 70, 0, 2];
        server.send(&[&[0, 0, 0, 1], &part([0; 4], -259)]).await?;
        // Nobody has asked for sound yet.
        server.expect(&update).await?;
        session.send(ScreenInput::Sound(true));
        let format = [255, 1, 0, 2, 3, 2, 0, 0, 0xbb, 0x80];
        server
            .expect(&[&format[..], &[255, 1, 0, 0]].concat())
            .await?;

        // A tenth of a second, and then the end.
        let samples = [1, 0, 0xff, 0xff].repeat(4800);
        let length = u32::try_from(samples.len())?.to_be_bytes();
        server
            .send(&[&[255, 1, 0, 1], &[255, 1, 0, 2], &length, &samples])
            .await?;
        server
            .send(&[
                &[255, 1, 0, 0],
                &[0, 0, 0, 1],
                &part([0, 0, 1, 1], 0),
                &[0; 4],
            ])
            .await?;
        // The picture after it shows that everything has been read.
        server.expect(&update).await?;
        let mut played = [[0; 2]; 4801];
        assert!(session.screen.sound.play(48_000, &mut played));
        assert_eq!(played.first(), Some(&[1, -1]));
        assert_eq!(played.get(4799..), Some([[1, -1], [0, 0]].as_slice()));

        session.send(ScreenInput::Sound(false));
        server.expect(&[255, 1, 0, 1]).await?;
        Ok(())
    })
}

#[test]
fn both_sides_share_what_was_copied() -> TestResult {
    run(async {
        let (near, far) = tokio::io::duplex(65536);
        let session = open_rfb(near);
        let mut server = Server::accept(far).await?;
        let head = |length: i32| [&[3, 0, 0, 0][..], &length.to_be_bytes()].concat();
        let own_head = |length: i32| [&[6, 0, 0, 0][..], &length.to_be_bytes()].concat();

        // The server can do everything with texts, and the client answers with the same.
        server.send(&[&head(-8), &[0x1f, 0, 0, 1], &[0; 4]]).await?;
        let mut answer = [0; 8];
        server.0.read_exact(&mut answer).await?;
        assert_eq!(answer.get(..4), Some([6, 0, 0, 0].as_slice()));
        let length = i32::from_be_bytes([answer[4], answer[5], answer[6], answer[7]]);
        let mut capabilities = vec![0; usize::try_from(length.unsigned_abs())?];
        server.0.read_exact(&mut capabilities).await?;
        assert_eq!(capabilities.get(..4), Some([0x1f, 0, 0, 1].as_slice()));

        // The guest has copied something.
        server.send(&[&head(-4), &[0x08, 0, 0, 1]]).await?;
        server
            .expect(&[&own_head(-4)[..], &[0x02, 0, 0, 1]].concat())
            .await?;
        let text = "Çay\nikinci";
        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::fast());
        zlib.write_all(&u32::try_from(text.len())?.to_be_bytes())?;
        zlib.write_all(text.as_bytes())?;
        let packed = zlib.finish()?;
        let size = -i32::try_from(packed.len() + 4)?;
        server
            .send(&[&head(size), &[0x10, 0, 0, 1], &packed])
            .await?;
        let state = wait(&session, |state| state.clipboard.is_some()).await?;
        assert_eq!(state.clipboard.as_deref(), Some(text));

        // Something is copied here, and the guest wants it.
        session.send(ScreenInput::Clipboard("şeker".to_owned()));
        server
            .expect(&[&own_head(-4)[..], &[0x08, 0, 0, 1]].concat())
            .await?;
        server.send(&[&head(-4), &[0x02, 0, 0, 1]]).await?;
        server.0.read_exact(&mut answer).await?;
        let length = i32::from_be_bytes([answer[4], answer[5], answer[6], answer[7]]);
        let mut provided = vec![0; usize::try_from(length.unsigned_abs())?];
        server.0.read_exact(&mut provided).await?;
        assert_eq!(provided.get(..4), Some([0x10, 0, 0, 1].as_slice()));
        let mut content = Vec::new();
        let packed = provided.get(4..).unwrap_or_default();
        std::io::Read::read_to_end(&mut ZlibDecoder::new(packed), &mut content)?;
        assert_eq!(content.get(..4), Some([0, 0, 0, 6].as_slice()));
        assert_eq!(content.get(4..), Some("şeker".as_bytes()));
        Ok(())
    })
}
