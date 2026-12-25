//! Copies virtual machines from the datastores of an ESXi host or vCenter over HTTPS.

use futures_util::StreamExt;
use reqwest::{Method, Url};
use whiter_client::{is_pin_mismatch, pinned_tls_config};
use whiter_core::vm::validate_import_path;
use whiter_core::{CoreError, CoreResult};
use whiter_storage::image::extent_names;
use zeroize::Zeroizing;

use crate::catalog::READ_TIMEOUT;
use crate::machine::invalid;
use crate::vmx::Vmx;
use crate::{Library, LibraryKind, Progress};

const MAX_TEXT: u64 = 1024 * 1024;

/// A virtual machine on an ESXi host. It has to be shut down and without snapshots, because the
/// host locks disks that are in use.
pub struct EsxiSource {
    /// Name or address, optionally with a port.
    pub host: String,
    pub username: String,
    pub password: Zeroizing<String>,
    /// `ha-datacenter` on a host that is not part of a vCenter.
    pub datacenter: String,
    pub datastore: String,
    /// Path of the `.vmx` file on the datastore, such as `web/web.vmx`.
    pub vmx_path: String,
    /// SHA-256 fingerprint of the certificate. Without it the certificate has to be issued by a
    /// public authority, which the default one of ESXi is not.
    pub certificate_sha256: Option<String>,
}

impl EsxiSource {
    /// Checks everything that does not need the host.
    pub fn validate(&self) -> CoreResult<()> {
        self.url(&self.vmx_path)?;
        if let Some(fingerprint) = &self.certificate_sha256 {
            pinned_tls_config(fingerprint).map_err(|err| invalid(err.to_string()))?;
        }
        if !self.vmx_path.to_ascii_lowercase().ends_with(".vmx") {
            return Err(invalid("the path must lead to a .vmx file"));
        }
        Ok(())
    }

    fn url(&self, path: &str) -> CoreResult<Url> {
        let is_host = !self.host.is_empty()
            && self.host.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
            });
        let mut url = Url::parse(&format!("https://{}/folder", self.host))
            .ok()
            .filter(|_| is_host)
            .ok_or_else(|| invalid("invalid host name"))?;
        let segments = path.trim_start_matches('/').split('/');
        if segments.clone().any(|part| matches!(part, "" | "." | "..")) {
            return Err(invalid("invalid path on the datastore"));
        }
        // Encodes everything that has a meaning in addresses.
        if let Ok(mut parts) = url.path_segments_mut() {
            parts.extend(segments);
        }
        url.query_pairs_mut()
            .append_pair("dcPath", &self.datacenter)
            .append_pair("dsName", &self.datastore);
        Ok(url)
    }

    fn client(&self) -> CoreResult<reqwest::Client> {
        let mut builder = reqwest::Client::builder()
            .https_only(true)
            // Credentials must not follow to another host.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(READ_TIMEOUT)
            .read_timeout(READ_TIMEOUT);
        if let Some(fingerprint) = &self.certificate_sha256 {
            let tls = pinned_tls_config(fingerprint).map_err(|err| invalid(err.to_string()))?;
            builder = builder.use_preconfigured_tls(tls);
        }
        builder
            .build()
            .map_err(|err| CoreError::Storage(format!("failed to set up TLS: {err}")))
    }

    async fn request(
        &self,
        client: &reqwest::Client,
        method: Method,
        path: &str,
    ) -> CoreResult<reqwest::Response> {
        let response = client
            .request(method, self.url(path)?)
            .basic_auth(&self.username, Some(self.password.as_str()))
            .send()
            .await
            .map_err(|err| {
                if is_pin_mismatch(&err) {
                    return CoreError::Conflict(format!(
                        "{} does not have the expected certificate",
                        self.host
                    ));
                }
                CoreError::Conflict(format!("{} cannot be reached: {err}", self.host))
            })?;
        let hint = match response.status().as_u16() {
            200 => return Ok(response),
            401 | 403 => ", check the user name and password",
            404 => ", check the datacenter, datastore, and path",
            // ESXi answers like this for disks that are in use.
            500 => ", the virtual machine has to be shut down",
            _ => "",
        };
        Err(CoreError::Conflict(format!(
            "{} answered {} for '{path}'{hint}",
            self.host,
            response.status()
        )))
    }

    async fn get_text(&self, client: &reqwest::Client, path: &str) -> CoreResult<String> {
        let response = self.request(client, Method::GET, path).await?;
        let mut content = Vec::new();
        let mut stream = Box::pin(response.bytes_stream());
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|err| CoreError::Conflict(format!("the transfer failed: {err}")))?;
            content.extend_from_slice(&chunk);
            if content.len() as u64 > MAX_TEXT {
                return Err(invalid(format!("'{path}' is not a description")));
            }
        }
        Ok(String::from_utf8_lossy(&content).into_owned())
    }

    /// Copies the description and all disks into the new directory `name` of the imports.
    /// Returns the path to import.
    pub async fn pull(
        &self,
        library: &Library,
        name: &str,
        progress: &Progress,
    ) -> CoreResult<String> {
        self.validate()?;
        let file = |file: &str| -> CoreResult<String> {
            let path = format!("{name}/{file}");
            validate_import_path(&path)?;
            Ok(path)
        };
        let (dir, vmx_name) = self
            .vmx_path
            .rsplit_once('/')
            .unwrap_or(("", &self.vmx_path));
        let target = file(vmx_name)?;
        if library.dir(LibraryKind::Import).join(name).exists() {
            return Err(CoreError::Conflict(format!(
                "'{name}' already exists in the library"
            )));
        }
        let result = self
            .pull_files(library, dir, vmx_name, &file, progress)
            .await;
        if result.is_err() {
            // Nothing has been stored if the very first request failed.
            let _ = library.delete(LibraryKind::Import, name);
        }
        result.map(|()| target)
    }

    async fn pull_files(
        &self,
        library: &Library,
        dir: &str,
        vmx_name: &str,
        file: &impl Fn(&str) -> CoreResult<String>,
        progress: &Progress,
    ) -> CoreResult<()> {
        let client = self.client()?;
        let in_dir = |name: &str| match dir {
            "" => name.to_owned(),
            dir => format!("{dir}/{name}"),
        };
        let text = self.get_text(&client, &in_dir(vmx_name)).await?;
        let vmx = Vmx::parse(&text);
        vmx.ensure_readable()?;
        let mut downloads = Vec::new();
        for (_, disk) in vmx.disks() {
            if disk.contains('/') {
                return Err(invalid(format!(
                    "disk '{disk}' is on another datastore, move it to the others first"
                )));
            }
            let descriptor = self.get_text(&client, &in_dir(disk)).await?;
            for extent in extent_names(&descriptor)? {
                downloads.push((file(&extent)?, in_dir(&extent)));
            }
            self.store_text(library, &file(disk)?, descriptor).await?;
        }
        // Asks for all sizes first, so that progress means something.
        progress.restart(0);
        for (_, path) in &downloads {
            let response = self.request(&client, Method::HEAD, path).await?;
            progress.expect_more(content_length(&response).unwrap_or(0));
        }
        for (target, path) in downloads {
            let response = self.request(&client, Method::GET, &path).await?;
            let expected = content_length(&response);
            let content = Box::pin(response.bytes_stream());
            let stored = library
                .store(LibraryKind::Import, &target, content, None, progress)
                .await?;
            if expected.is_some_and(|expected| expected != stored.size_bytes) {
                return Err(CoreError::Conflict(format!("'{path}' is incomplete")));
            }
        }
        // Written last, because it is what makes the import usable.
        self.store_text(library, &file(vmx_name)?, text).await
    }

    async fn store_text(&self, library: &Library, name: &str, text: String) -> CoreResult<()> {
        let content = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(text)]);
        library
            .store(
                LibraryKind::Import,
                name,
                content,
                None,
                &Progress::default(),
            )
            .await
            .map(|_| ())
    }
}

/// From the header, because the size of the body is always zero for `HEAD`.
fn content_length(response: &reqwest::Response) -> Option<u64> {
    let value = response.headers().get(reqwest::header::CONTENT_LENGTH)?;
    value.to_str().ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::Arc;

    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use sha2::{Digest, Sha256};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::server::TlsStream;

    use super::*;
    use crate::library::tests::{TestResult, library, run};

    type Files = Arc<HashMap<&'static str, Vec<u8>>>;

    struct Tls(TcpListener, TlsAcceptor);

    impl axum::serve::Listener for Tls {
        type Io = TlsStream<TcpStream>;
        type Addr = SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            loop {
                if let Ok((stream, address)) = self.0.accept().await
                    // Fails for clients that reject the certificate.
                    && let Ok(stream) = self.1.accept(stream).await
                {
                    return (stream, address);
                }
            }
        }

        fn local_addr(&self) -> std::io::Result<Self::Addr> {
            self.0.local_addr()
        }
    }

    /// Answers like the datastore browser of an ESXi host.
    async fn folder(
        State(files): State<Files>,
        Path(path): Path<String>,
        Query(query): Query<HashMap<String, String>>,
        headers: HeaderMap,
    ) -> Result<Vec<u8>, StatusCode> {
        // root:p@ss
        let authorization = headers.get("authorization").and_then(|h| h.to_str().ok());
        if authorization != Some("Basic cm9vdDpwQHNz") {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if query.get("dsName").map(String::as_str) != Some("data store")
            || query.get("dcPath").map(String::as_str) != Some("ha-datacenter")
        {
            return Err(StatusCode::NOT_FOUND);
        }
        files
            .get(path.as_str())
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)
    }

    async fn serve(
        files: HashMap<&'static str, Vec<u8>>,
    ) -> Result<EsxiSource, Box<dyn std::error::Error>> {
        #[allow(deprecated, reason = "ring is the workspace's only TLS provider")]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let generated = rcgen::generate_simple_self_signed(vec!["esxi.local".to_owned()])?;
        let certificate = generated.cert.der().clone();
        let fingerprint = hex::encode(Sha256::digest(&certificate));
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der()));
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let app = axum::Router::new()
            .route("/folder/{*path}", axum::routing::get(folder))
            .with_state(Arc::new(files));
        let listener = Tls(listener, TlsAcceptor::from(Arc::new(config)));
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(EsxiSource {
            host: address.to_string(),
            username: "root".to_owned(),
            password: Zeroizing::new("p@ss".to_owned()),
            datacenter: "ha-datacenter".to_owned(),
            datastore: "data store".to_owned(),
            vmx_path: "Web 1/Web 1.vmx".to_owned(),
            certificate_sha256: Some(fingerprint),
        })
    }

    fn files(descriptor: &str) -> HashMap<&'static str, Vec<u8>> {
        let vmx =
            "displayName = \"Web 1\"\nmemSize = \"2048\"\nscsi0:0.fileName = \"Web 1.vmdk\"\n";
        HashMap::from([
            ("Web 1/Web 1.vmx", vmx.as_bytes().to_vec()),
            ("Web 1/Web 1.vmdk", descriptor.as_bytes().to_vec()),
            ("Web 1/Web 1-flat.vmdk", vec![5; 1024 * 1024]),
        ])
    }

    const DESCRIPTOR: &str =
        "# Disk DescriptorFile\nparentCID=ffffffff\nRW 2048 VMFS \"Web 1-flat.vmdk\"\n";

    #[test]
    fn virtual_machines_are_copied_with_all_their_disks() -> TestResult {
        run(async {
            let root = tempfile::tempdir()?;
            let library = library(root.path())?;
            let progress = Progress::default();
            let mut source = serve(files(DESCRIPTOR)).await?;
            let imported = source.pull(&library, "web", &progress).await?;
            assert_eq!(imported, "web/Web 1.vmx");
            assert_eq!((progress.done(), progress.total()), (1 << 20, 1 << 20));
            let import_dir = library.dir(LibraryKind::Import);
            let machine = crate::inspect(import_dir, &imported)?;
            assert_eq!((&*machine.name, machine.memory_mib), ("Web-1", Some(2048)));
            let sizes: Vec<u64> = machine
                .disks
                .iter()
                .map(|disk| disk.virtual_bytes)
                .collect();
            assert_eq!(sizes, [1 << 20]);
            assert!(source.pull(&library, "web", &progress).await.is_err());

            // Nothing remains of failed attempts.
            source.password = Zeroizing::new("wrong".to_owned());
            assert!(source.pull(&library, "other", &progress).await.is_err());
            source.password = Zeroizing::new("p@ss".to_owned());
            for pin in [Some("0".repeat(64)), None] {
                source.certificate_sha256 = pin;
                assert!(source.pull(&library, "other", &progress).await.is_err());
            }
            for hostile in ["/etc/shadow", "../../x", "missing.vmdk"] {
                let descriptor = DESCRIPTOR.replace("Web 1-flat.vmdk", hostile);
                let source = serve(files(&descriptor)).await?;
                assert!(source.pull(&library, "other", &progress).await.is_err());
            }
            assert!(!import_dir.join("other").exists());
            Ok(())
        })
    }

    #[test]
    fn addresses_cannot_be_redirected_by_names() -> CoreResult<()> {
        let mut source = EsxiSource {
            host: "esxi.local".to_owned(),
            username: String::new(),
            password: Zeroizing::default(),
            datacenter: "a&dsName=x".to_owned(),
            datastore: "d#s".to_owned(),
            vmx_path: "a?b/c.vmx".to_owned(),
            certificate_sha256: None,
        };
        assert_eq!(
            source.url(&source.vmx_path)?.as_str(),
            "https://esxi.local/folder/a%3Fb/c.vmx?dcPath=a%26dsName%3Dx&dsName=d%23s"
        );
        assert!(source.url("a/../../sdk").is_err());
        source.host = "user@evil/x".to_owned();
        assert!(source.validate().is_err());
        Ok(())
    }
}
