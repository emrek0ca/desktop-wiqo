//! Over-the-air updates of the window's interface (the `ui` folder), the desktop's answer to the phone's OTA: a change to the screens reaches every
//! installed copy without a new release. Only HTML, CSS, JS and pictures travel this way; Rust (commands, permissions, the agent) still needs a release.
//!
//! The server keeps `desktop-updates/ui/latest.json`: `{ "app": "0.1.8", "version": 3, "url": ".../ui-0.1.8-3.zip", "signature": "<base64>" }`.
//! A bundle is used only by the exact app version it was built for (`app`), so a newer binary never runs an older interface, and only when the
//! zip's minisign signature checks against the updater's own public key (tauri.conf.json): whoever can sign an app release can sign this, nobody else.
//! A new bundle is downloaded in the background and used from the next launch, as on the phone. Any failure leaves the interface built into the app.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tauri::utils::assets::{AssetKey, AssetsIter, CspHash};
use tauri::{App, Assets, Runtime};

const FEED: &str = "https://api.wiqoai.com/desktop-updates/ui/latest.json";
/// The updater's public key, as in tauri.conf.json (plugins.updater.pubkey).
const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDQ1MTk0MTkzRTA5QkEyNTYKUldSV29wdmdrMEVaUmZEZm9kVXFIa1FUZld0d0xqL1RtVmR0Q0xWVW5oaFV3anZvN0sxUHBVUTgK";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_BUNDLE: usize = 40 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Release {
    app: String,
    version: u64,
    url: String,
    signature: String,
}

fn folder() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("com.wiqo.desktop").join("ui-ota"))
}

fn verify(zip: &[u8], signature_b64: &str) -> bool {
    let engine = base64::engine::general_purpose::STANDARD;
    let (Ok(key_text), Ok(sig_text)) = (engine.decode(PUBKEY), engine.decode(signature_b64.trim()))
    else {
        return false;
    };
    let (Ok(key_text), Ok(sig_text)) = (String::from_utf8(key_text), String::from_utf8(sig_text))
    else {
        return false;
    };
    let (Ok(key), Ok(signature)) = (
        minisign_verify::PublicKey::decode(&key_text),
        minisign_verify::Signature::decode(&sig_text),
    ) else {
        return false;
    };
    key.verify(zip, &signature, true).is_ok()
}

/// The zip's files by their asset key ("/index.html"); `None` when it is not a sound bundle.
fn unpack(zip: &[u8]) -> Option<HashMap<String, Vec<u8>>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip)).ok()?;
    let mut files = HashMap::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).ok()?;
        if file.is_dir() {
            continue;
        }
        let name = file.enclosed_name()?.to_string_lossy().replace('\\', "/");
        let mut bytes = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut bytes).ok()?;
        files.insert(format!("/{name}"), bytes);
    }
    files.contains_key("/index.html").then_some(files)
}

/// The bundle kept from an earlier download, checked again on every launch.
fn load_active() -> Option<(u64, HashMap<String, Vec<u8>>)> {
    let dir = folder()?;
    let release: Release =
        serde_json::from_slice(&std::fs::read(dir.join("active.json")).ok()?).ok()?;
    if release.app != APP_VERSION {
        return None;
    }
    let zip = std::fs::read(dir.join("active.zip")).ok()?;
    if !verify(&zip, &release.signature) {
        tracing::warn!(
            "ui-ota: the kept bundle's signature does not check; using the built-in interface"
        );
        return None;
    }
    unpack(&zip).map(|files| (release.version, files))
}

/// The app's assets with a verified bundle laid over them: a file the bundle has comes from it, anything else from the app itself.
pub struct OtaAssets<R: Runtime> {
    files: HashMap<String, Vec<u8>>,
    embedded: Box<dyn Assets<R>>,
}

impl<R: Runtime> Assets<R> for OtaAssets<R> {
    fn setup(&self, app: &App<R>) {
        self.embedded.setup(app);
    }

    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        match self.files.get(key.as_ref()) {
            Some(bytes) => Some(Cow::Borrowed(bytes.as_slice())),
            None => self.embedded.get(key),
        }
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        let own = self
            .files
            .iter()
            .map(|(key, bytes)| (Cow::Borrowed(key.as_str()), Cow::Borrowed(bytes.as_slice())));
        let rest = self
            .embedded
            .iter()
            .filter(|(key, _)| !self.files.contains_key(key.as_ref()));
        Box::new(own.chain(rest))
    }

    fn csp_hashes(&self, html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        // The built-in page's hashes do not describe a page from a bundle (the interface keeps no inline scripts; the CSP allows its own files).
        if self.files.contains_key(html_path.as_ref()) {
            Box::new(std::iter::empty())
        } else {
            self.embedded.csp_hashes(html_path)
        }
    }
}

/// The version of the bundle in use (0 = the built-in interface), for the update check.
static ACTIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Lays a kept, verified bundle over the app's own assets (call before the app is built).
pub fn install<R: Runtime>(context: &mut tauri::Context<R>) {
    let Some((version, files)) = load_active() else {
        return;
    };
    tracing::info!(
        "ui-ota: interface bundle {version} ({} files) for {APP_VERSION}",
        files.len()
    );
    ACTIVE.store(version, std::sync::atomic::Ordering::Relaxed);
    let placeholder: Box<dyn Assets<R>> = Box::new(OtaAssets::<R> {
        files: HashMap::new(),
        embedded: Box::new(Empty),
    });
    let embedded = context.set_assets(placeholder);
    context.set_assets(Box::new(OtaAssets { files, embedded }));
}

struct Empty;
impl<R: Runtime> Assets<R> for Empty {
    fn get(&self, _key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        None
    }
    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }
    fn csp_hashes(&self, _html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

async fn check_once(http: &reqwest::Client) -> Result<Option<u64>, String> {
    let release: Release = http
        .get(FEED)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if release.app != APP_VERSION
        || release.version <= ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
    {
        return Ok(None);
    }
    if !release
        .url
        .starts_with("https://api.wiqoai.com/desktop-updates/ui/")
    {
        return Err("unexpected bundle address".into());
    }
    let zip = http
        .get(&release.url)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    if zip.len() > MAX_BUNDLE {
        return Err("bundle too large".into());
    }
    if !verify(&zip, &release.signature) {
        return Err("signature does not check".into());
    }
    if unpack(&zip).is_none() {
        return Err("not a sound bundle".into());
    }
    let dir = folder().ok_or("no data folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Written next to the active files and renamed over them, so a crash midway never leaves half a bundle.
    std::fs::write(dir.join("next.zip"), &zip).map_err(|e| e.to_string())?;
    std::fs::write(
        dir.join("next.json"),
        serde_json::to_vec(&release).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(dir.join("next.zip"), dir.join("active.zip")).map_err(|e| e.to_string())?;
    std::fs::rename(dir.join("next.json"), dir.join("active.json")).map_err(|e| e.to_string())?;
    ACTIVE.store(release.version, std::sync::atomic::Ordering::Relaxed);
    Ok(Some(release.version))
}

/// Looks for a newer interface at launch and every six hours; a downloaded one tells the window (`ui-ota-ready`) and is used from the next launch.
pub fn watch<R: Runtime>(app: tauri::AppHandle<R>) {
    use tauri::Emitter;
    tauri::async_runtime::spawn(async move {
        let http = reqwest::Client::new();
        loop {
            match check_once(&http).await {
                Ok(Some(version)) => {
                    tracing::info!(
                        "ui-ota: interface {version} downloaded; used from the next launch"
                    );
                    let _ = app.emit("ui-ota-ready", version);
                }
                Ok(None) => {}
                Err(error) => tracing::warn!("ui-ota: check failed: {error}"),
            }
            tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        }
    });
}

/// The version of the interface in use, for Ayarlar (0 = built in).
#[tauri::command]
pub fn ui_version() -> String {
    match ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        0 => APP_VERSION.to_string(),
        v => format!("{APP_VERSION} · arayüz {v}"),
    }
}
