//! Wiqo for the desktop: one window (pairing, status, phones, permissions, activity) and a tray icon, around the same runtime the `wiqo-agent` command uses.
//! Closing the window keeps Wiqo running in the tray, so the phone can still reach this computer; "Çık" in the tray menu stops it.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Arc, Mutex};

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use wiqo_agent::{Desktop, Event, PairingOffer, Snapshot};

mod ear;
mod login_item;
mod package;
mod symbols;
mod ui_ota;

/// The login item starts Wiqo with this: straight to the tray, no window.
const HIDDEN_ARG: &str = "--hidden";

struct App {
    desktop: Arc<Desktop>,
    /// The version of a newer release the updater found, waiting for the person's click on the small update button.
    update: Mutex<Option<String>>,
    /// The one pairing code that is waiting for a phone, and the task that waits. Asking for a code again returns this one while it is valid:
    /// two live codes would mean one of them is never watched, and a phone that scans it waits for nothing.
    pairing: Mutex<Option<(PairingOffer, tokio::task::JoinHandle<()>)>>,
    /// Stops a Google sign-in that is waiting for the browser.
    google_cancel: Arc<tokio::sync::Notify>,
    /// The on-device speech recognition and its model.
    ear: Arc<ear::Ear>,
    discover_link: Mutex<Option<DiscoverLink>>,
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", content = "code", rename_all = "lowercase")]
enum DiscoverLink {
    Mission(String),
    Problem(String),
}

type Reply<T> = Result<T, String>;

fn text<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

#[tauri::command]
fn snapshot(app: State<'_, App>) -> Snapshot {
    app.desktop.snapshot()
}

/// Shows a new pairing code and waits for a phone in the background; the window hears `paired` or `pairing-failed`.
#[tauri::command]
async fn start_pairing(handle: AppHandle, app: State<'_, App>) -> Reply<PairingOffer> {
    if let Some((offer, task)) = app.pairing.lock().map_err(text)?.as_ref() {
        if !task.is_finished() && offer.seconds_left() > 60 {
            return Ok(offer.clone());
        }
    }
    let offer = app.desktop.start_pairing().await.map_err(text)?;
    let (desktop, waiting) = (app.desktop.clone(), offer.clone());
    let task = tokio::spawn(async move {
        if let Err(error) = desktop.finish_pairing(&waiting).await {
            tracing::warn!("pairing: {error}");
            let _ = handle.emit("pairing-failed", error.to_string());
        }
    });
    if let Some((_, previous)) = app
        .pairing
        .lock()
        .map_err(text)?
        .replace((offer.clone(), task))
    {
        previous.abort();
    }
    Ok(offer)
}

#[tauri::command]
fn cancel_pairing(app: State<'_, App>) -> Reply<()> {
    if let Some((_, task)) = app.pairing.lock().map_err(text)?.take() {
        task.abort();
    }
    Ok(())
}

#[tauri::command]
async fn remove_phone(app: State<'_, App>, pairing_id: String) -> Reply<Snapshot> {
    app.desktop.remove_phone(&pairing_id).await.map_err(text)?;
    Ok(app.desktop.snapshot())
}

#[tauri::command]
async fn set_connected(app: State<'_, App>, on: bool) -> Reply<Snapshot> {
    if on {
        app.desktop.connect();
    } else {
        app.desktop.disconnect();
    }
    Ok(app.desktop.snapshot())
}

#[tauri::command]
fn permissions(app: State<'_, App>) -> Vec<wiqo_agent::permissions::Permission> {
    app.desktop.permissions()
}

/// Shows the system dialog (or opens System Settings) for one permission; the dialog blocks, so it runs off the UI thread.
#[tauri::command]
async fn request_permission(
    app: State<'_, App>,
    id: String,
) -> Reply<Vec<wiqo_agent::permissions::Permission>> {
    let desktop = app.desktop.clone();
    tokio::task::spawn_blocking(move || desktop.request_permission(&id))
        .await
        .map_err(text)
}

/// Screen Recording takes effect only in a new process.
#[tauri::command]
fn restart_app(handle: AppHandle) {
    handle.restart();
}

/// The version waiting to be installed, for a window that opened after the updater found it.
#[tauri::command]
fn pending_update(app: State<'_, App>) -> Option<String> {
    app.update.lock().ok().and_then(|version| version.clone())
}

/// The small update button: downloads the newer release (the updater checks its signature against the key in tauri.conf.json), installs it and restarts.
#[tauri::command]
async fn install_update(handle: AppHandle) -> Reply<()> {
    use tauri_plugin_updater::UpdaterExt;
    let updater = handle.updater().map_err(text)?;
    let Some(update) = updater.check().await.map_err(text)? else {
        return Ok(());
    };
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(text)?;
    handle.restart()
}

/// Starts with the computer (hidden, in the tray), so the phone never finds the desktop offline after a restart.
#[tauri::command]
fn autostart(handle: AppHandle) -> bool {
    login_item::is_enabled(&handle)
}

#[tauri::command]
fn set_autostart(handle: AppHandle, on: bool) -> Reply<bool> {
    login_item::set(&handle, on)?;
    Ok(login_item::is_enabled(&handle))
}

/// "Sorun bildir": sends the report (with the diagnostics when allowed) or saves it on the Desktop; a saved file is shown in the file manager.
#[tauri::command]
async fn report_problem(
    app: State<'_, App>,
    report: wiqo_agent::ProblemReport,
) -> Reply<wiqo_agent::ReportOutcome> {
    let outcome = app.desktop.report_problem(report).await.map_err(text)?;
    if let Some(path) = &outcome.saved_to {
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("/usr/bin/open")
            .arg("-R")
            .arg(path)
            .status();
        #[cfg(windows)]
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{path}"))
            .status();
        // Linux file managers have no common "select": the folder opens.
        #[cfg(target_os = "linux")]
        let _ = std::process::Command::new("xdg-open")
            .arg(
                std::path::Path::new(path)
                    .parent()
                    .unwrap_or(std::path::Path::new(path)),
            )
            .status();
    }
    Ok(outcome)
}

/// How many crash reports were written since the window last asked (each is reported once).
#[tauri::command]
fn unseen_crashes() -> usize {
    wiqo_agent::diagnostics::unseen_crashes()
}

/// "Geri al" for one command (`key`) or a whole task (`task`).
#[tauri::command]
async fn undo(app: State<'_, App>, key: Option<String>, task: Option<String>) -> Reply<String> {
    let desktop = app.desktop.clone();
    tokio::task::spawn_blocking(move || desktop.undo(key.as_deref(), task.as_deref()))
        .await
        .map_err(text)?
        .map_err(text)
}

// ----- chat -----

#[tauri::command]
fn chat_account(app: State<'_, App>) -> Option<String> {
    app.desktop.chat.email()
}

/// Work on this computer that the app was closed in the middle of (told once each): the window offers to go on with it.
#[tauri::command]
async fn chat_interrupted(app: State<'_, App>) -> Reply<Vec<serde_json::Value>> {
    let desktop = app.desktop.clone();
    tokio::task::spawn_blocking(move || desktop.chat.interrupted())
        .await
        .map_err(text)
}

/// Signs in and makes this computer the account's device (online at once).
#[tauri::command]
async fn sign_in(app: State<'_, App>, email: String, password: String) -> Reply<Snapshot> {
    app.desktop.sign_in(&email, &password).await.map_err(text)?;
    Ok(app.desktop.snapshot())
}

/// The interface (the phone app's screens) signed in: this computer joins with the same session.
#[tauri::command]
async fn adopt_session(app: State<'_, App>, token: String) -> Reply<Snapshot> {
    app.desktop.adopt_session(&token).await.map_err(text)?;
    Ok(app.desktop.snapshot())
}

/// Errors from the interface (the phone app's screens) go to desktop.log, so a blank window can be explained.
#[tauri::command]
fn ui_log(message: String) {
    tracing::warn!("ui: {}", message.chars().take(4000).collect::<String>());
}

/// This computer's session, so the interface opens signed in.
#[tauri::command]
fn session_token(app: State<'_, App>) -> Option<String> {
    app.desktop.chat.session_token()
}

#[tauri::command]
async fn register(
    app: State<'_, App>,
    email: String,
    password: String,
    invite: String,
) -> Reply<Snapshot> {
    app.desktop
        .register(&email, &password, &invite)
        .await
        .map_err(text)?;
    Ok(app.desktop.snapshot())
}

/// Opens Google's page in the browser; the answer comes back as a `wiqo://oauth-callback` link (see `main`).
#[tauri::command]
async fn google_sign_in(app: State<'_, App>) -> Reply<Option<Snapshot>> {
    let cancel = app.google_cancel.clone();
    match app.desktop.google_sign_in(open_browser, &cancel).await {
        Ok(_) => Ok(Some(app.desktop.snapshot())),
        // An older server: the answer comes back as a wiqo:// link instead (`signed-in` / `sign-in-failed` events).
        Err(error) if error.to_string() == "WAITING_FOR_LINK" => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

#[tauri::command]
fn cancel_google_sign_in(app: State<'_, App>) {
    app.google_cancel.notify_waiters();
}

#[tauri::command]
async fn forgot_password(app: State<'_, App>, email: String) -> Reply<String> {
    app.desktop.chat.forgot_password(&email).await.map_err(text)
}

#[tauri::command]
async fn reset_password(
    app: State<'_, App>,
    email: String,
    code: String,
    password: String,
) -> Reply<Snapshot> {
    app.desktop
        .reset_password(&email, &code, &password)
        .await
        .map_err(text)?;
    Ok(app.desktop.snapshot())
}

/// A system notification (Notification Center on the Mac, the Action Center on Windows): the window says when a reply or an approval is
/// waiting while the person is in another app.
#[tauri::command]
fn notify(handle: AppHandle, title: String, body: String) {
    use tauri_plugin_notification::NotificationExt;
    let body: String = body.chars().take(240).collect();
    let _ = handle
        .notification()
        .builder()
        .title(title)
        .body(body)
        .show();
}

#[tauri::command]
fn voice_model_status(app: State<'_, App>) -> ear::ModelStatus {
    app.ear.status()
}

#[tauri::command]
fn voice_model_retry(app: State<'_, App>, handle: AppHandle) {
    app.ear.ensure_model(handle);
}

/// 16-bit mono PCM out of the window's own WAV (a 44-byte header and nothing else).
#[allow(clippy::chunks_exact_to_as_chunks)]
fn samples_of(wav: &[u8]) -> Vec<f32> {
    wav.get(44..)
        .unwrap_or_default()
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
        .collect()
}

/// Dictation: the words of a recording (a 16 kHz WAV), recognised on this computer by the on-device model: free, private, offline.
/// Until the first-launch download is done it says how far that is.
#[tauri::command]
async fn listen_transcribe(app: State<'_, App>, audio: String, language: String) -> Reply<String> {
    use base64::Engine as _;
    let status = app.ear.status();
    if status.state != "ready" {
        return Err(match status.state.as_str() {
            "downloading" => format!(
                "Ses paketi iniyor (%{}); bitince yazdırabilirsin.",
                (status.progress * 100.0).round()
            ),
            _ => {
                "Ses paketi henüz yok; internet bağlantını kontrol edip Ses paketi uyarısına dokun."
                    .to_string()
            }
        });
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&audio)
        .map_err(|_| "Ses verisi geçersiz.".to_string())?;
    let ear = app.ear.clone();
    tauri::async_runtime::spawn_blocking(move || ear.transcribe(&samples_of(&bytes), &language))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn connectors(app: State<'_, App>) -> Reply<serde_json::Value> {
    app.desktop.chat.connectors().await.map_err(text)
}

/// Opens Studid's university sign-in in the browser; the result comes back as a `connector-result` event with provider "academic".
#[tauri::command]
async fn academic_verify(app: State<'_, App>) -> Reply<()> {
    let url = app.desktop.chat.academic_start().await.map_err(text)?;
    if !url.starts_with("https://") {
        return Err("Doğrulama adresi güvenli değil; açılmadı.".into());
    }
    open_browser(&url);
    Ok(())
}

/// Opens the provider's consent page in the browser; the result comes back as a `connector-result` event.
#[tauri::command]
async fn connector_connect(app: State<'_, App>, provider: String) -> Reply<()> {
    let url = app
        .desktop
        .chat
        .connector_start(&provider)
        .await
        .map_err(text)?;
    // The consent page is a web page: nothing else (file:, smb:, another app's scheme) is opened for a server-supplied address.
    if !url.starts_with("https://") {
        return Err("Bağlantı adresi güvenli değil; açılmadı.".into());
    }
    open_browser(&url);
    Ok(())
}

#[tauri::command]
async fn connector_disconnect(app: State<'_, App>, provider: String) -> Reply<()> {
    app.desktop
        .chat
        .connector_disconnect(&provider)
        .await
        .map_err(text)
}

#[tauri::command]
async fn connector_access(app: State<'_, App>, provider: String, level: String) -> Reply<()> {
    app.desktop
        .chat
        .connector_access(&provider, &level)
        .await
        .map_err(text)
}

#[tauri::command]
async fn mcp_accept_changes(app: State<'_, App>, server: u64) -> Reply<()> {
    app.desktop
        .chat
        .mcp_accept_changes(server)
        .await
        .map_err(text)
}

#[tauri::command]
async fn mcp_allow_tools(app: State<'_, App>, server: u64, tools: Vec<String>) -> Reply<()> {
    app.desktop
        .chat
        .mcp_allow_tools(server, &tools)
        .await
        .map_err(text)
}

#[tauri::command]
async fn mcp_remove(app: State<'_, App>, server: u64) -> Reply<()> {
    app.desktop.chat.mcp_remove(server).await.map_err(text)
}

#[tauri::command]
async fn profile(app: State<'_, App>) -> Reply<serde_json::Value> {
    app.desktop.chat.profile().await.map_err(text)
}

fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open")
        .arg(url)
        .status();
    #[cfg(windows)]
    let _ = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .status();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).status();
}

fn parse_discover_link(link: &str) -> Option<DiscoverLink> {
    let url = tauri::Url::parse(link).ok()?;
    if url.scheme() != "wiqo"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let code = url.path().strip_prefix('/')?;
    if code.len() != 8 || !code.bytes().all(|byte| matches!(byte.to_ascii_uppercase(), b'2'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z')) {
        return None;
    }
    let code = code.to_ascii_uppercase();
    match url.host_str()? {
        "recipe" => Some(DiscoverLink::Mission(code)),
        "problem" => Some(DiscoverLink::Problem(code)),
        _ => None,
    }
}

/// Shared Discover links wait for the window and its signed-in session; OAuth callbacks finish the existing sign-in flow.
fn handle_link(handle: &AppHandle, link: &str) {
    if let Some(discover_link) = parse_discover_link(link) {
        if let Ok(mut pending) = handle.state::<App>().discover_link.lock() {
            *pending = Some(discover_link);
        }
        show_window(handle);
        let _ = handle.emit("discover-link", ());
        return;
    }
    if !link.starts_with("wiqo://oauth-callback") {
        return;
    }
    show_window(handle);
    // A connected app (Gmail, Notion, ...) comes back through the same link as the sign-in; only the sign-in carries the provider "google-login".
    if let Ok(url) = tauri::Url::parse(link) {
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let provider = query.get("provider").cloned().unwrap_or_default();
        if !provider.is_empty() && provider != "google-login" {
            let _ = handle.emit(
                "connector-result",
                serde_json::json!({ "provider": provider, "status": query.get("status"), "message": query.get("message") }),
            );
            return;
        }
    }
    let (handle, link) = (handle.clone(), link.to_string());
    tauri::async_runtime::spawn(async move {
        let desktop = handle.state::<App>().desktop.clone();
        match desktop.google_finish(&link).await {
            Ok(email) => {
                let _ = handle.emit("signed-in", email);
            }
            Err(error) => {
                let _ = handle.emit("sign-in-failed", error.to_string());
            }
        }
    });
}

#[tauri::command]
async fn sign_out(app: State<'_, App>) -> Reply<Snapshot> {
    app.desktop.sign_out().await.map_err(text)?;
    Ok(app.desktop.snapshot())
}

/// Starts a message; its answer arrives as `chat` events with this `turn`.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn chat_send(
    app: State<'_, App>,
    turn: String,
    conversation: String,
    history: serde_json::Value,
    message: String,
    task_id: Option<String>,
    question_id: Option<String>,
    attachments: Option<serde_json::Value>,
    mission: Option<String>,
    cards: Option<serde_json::Value>,
) {
    let desktop = app.desktop.clone();
    let answer_to = task_id.zip(question_id);
    let attachments = attachments.unwrap_or(serde_json::Value::Null);
    tauri::async_runtime::spawn(async move {
        desktop
            .chat_send(
                &turn,
                &conversation,
                history,
                &message,
                answer_to,
                attachments,
                mission,
                cards.unwrap_or(serde_json::Value::Null),
            )
            .await
    });
}

/// A file from a reply, for showing it in the conversation: its type and base64 bytes (pictures and PDFs up to 12 MB).
#[tauri::command]
async fn artifact_preview(app: State<'_, App>, id: String) -> Reply<serde_json::Value> {
    use base64::Engine as _;
    let (mime, bytes) = app.desktop.chat.artifact(&id).await.map_err(text)?;
    if bytes.len() > 12 * 1024 * 1024 {
        return Err("Önizleme için çok büyük.".into());
    }
    Ok(
        serde_json::json!({ "mimeType": mime, "base64": base64::engine::general_purpose::STANDARD.encode(bytes) }),
    )
}

/// Saves a reply's file into Downloads (a taken name gets " 2") and opens it or shows it.
#[tauri::command]
async fn artifact_save(
    app: State<'_, App>,
    id: String,
    filename: String,
    open: bool,
) -> Reply<String> {
    let (_, bytes) = app.desktop.chat.artifact(&id).await.map_err(text)?;
    let folder = dirs_downloads().ok_or("İndirilenler klasörü bulunamadı.")?;
    let clean: String = filename
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '\0'))
        .collect();
    let name = if clean.trim().is_empty() {
        "Wiqo dosyası".to_string()
    } else {
        clean
    };
    // Only document and picture types are opened with the system handler; a script, shortcut or app file is saved but never launched.
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .unwrap_or_default();
    let open = open
        && matches!(
            extension.as_str(),
            "pdf"
                | "docx"
                | "doc"
                | "xlsx"
                | "xls"
                | "pptx"
                | "ppt"
                | "csv"
                | "txt"
                | "md"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "heic"
                | "rtf"
                | "json"
                | "zip"
        );
    let mut path = folder.join(&name);
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) => (stem.to_string(), format!(".{ext}")),
        None => (name.clone(), String::new()),
    };
    let mut index = 2;
    while path.exists() {
        path = folder.join(format!("{stem} {index}{ext}"));
        index += 1;
    }
    std::fs::write(&path, bytes).map_err(text)?;
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open")
        .args(if open { vec![] } else { vec!["-R"] })
        .arg(&path)
        .status();
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer")
        .arg(if open {
            path.display().to_string()
        } else {
            format!("/select,{}", path.display())
        })
        .status();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open")
        .arg(if open {
            path.as_path()
        } else {
            path.parent().unwrap_or(path.as_path())
        })
        .status();
    Ok(path.to_string_lossy().to_string())
}

fn dirs_downloads() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .map(|home| std::path::PathBuf::from(home).join("Downloads"))
        .filter(|path| path.is_dir())
}

/// Opens a web address from a card (a source, a map, a link) in the browser; only http(s).
#[tauri::command]
fn open_link(url: String) -> Reply<()> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("Bu bağlantı açılamaz.".into());
    }
    open_browser(&url);
    Ok(())
}

/// An SF Symbol as a PNG data address (macOS); `None` elsewhere, where the page draws its own SVG.
#[tauri::command]
fn symbol(name: String, size: f64, weight: Option<f64>) -> Option<String> {
    use base64::Engine as _;
    let bytes = symbols::png(&name, size.clamp(8.0, 64.0), weight.unwrap_or(0.0))?;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// "Geri al" on a chat card (file_undo).
#[tauri::command]
fn undo_record(app: State<'_, App>, id: String) -> Reply<String> {
    app.desktop.undo_record(&id).map_err(text)
}

#[tauri::command]
async fn chat_cancel(app: State<'_, App>, task: String, conversation: String) -> Reply<()> {
    app.desktop.stop_work();
    app.desktop.chat.cancel(&task, &conversation).await;
    Ok(())
}

#[tauri::command]
async fn chat_conversations(app: State<'_, App>) -> Reply<serde_json::Value> {
    app.desktop.chat.conversations().await.map_err(text)
}

/// Tariflerim: the person's recipes, a recording turned into one and its actions (used, delete). Sharing and shared ones go through Keşfet.
#[tauri::command]
async fn skills_list(app: State<'_, App>) -> Reply<serde_json::Value> {
    app.desktop.chat.skills().await.map_err(text)
}

#[tauri::command]
async fn skill_action(app: State<'_, App>, id: u64, action: String) -> Reply<serde_json::Value> {
    app.desktop
        .chat
        .skill_action(id, &action)
        .await
        .map_err(text)
}

/// Keşfet: one call to the server's `missions/` API (the feed, a Mission, publishing, likes, comments, people, notices).
#[tauri::command]
async fn missions_call(
    app: State<'_, App>,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Reply<serde_json::Value> {
    app.desktop
        .chat
        .missions(&method, &path, body)
        .await
        .map_err(text)
}

#[tauri::command]
async fn discover_image(app: State<'_, App>, url: String) -> Reply<String> {
    app.desktop.chat.discover_image(&url).await.map_err(text)
}

#[tauri::command]
fn take_discover_link(app: State<'_, App>) -> Reply<Option<DiscoverLink>> {
    if app.desktop.chat.email().is_none() {
        return Ok(None);
    }
    Ok(app.discover_link.lock().map_err(text)?.take())
}

/// Recipe packs: the list (no id) or one pack added to the person's recipes.
#[tauri::command]
async fn skill_packs(app: State<'_, App>, import: Option<String>) -> Reply<serde_json::Value> {
    app.desktop
        .chat
        .skill_packs(import.as_deref())
        .await
        .map_err(text)
}

/// "Bir kez göster": start, stop (the steps come back to be read), cancel, and the steps sent to become a recipe.
#[tauri::command]
fn record_start(app: State<'_, App>) -> String {
    app.desktop.record_start()
}

#[tauri::command]
fn record_stop(app: State<'_, App>) -> serde_json::Value {
    app.desktop.record_stop()
}

#[tauri::command]
fn record_cancel(app: State<'_, App>) {
    app.desktop.record_cancel()
}

#[tauri::command]
fn recording_since(app: State<'_, App>) -> Option<String> {
    app.desktop.recording_since()
}

#[tauri::command]
async fn record_to_skill(
    app: State<'_, App>,
    events: serde_json::Value,
    note: Option<String>,
) -> Reply<serde_json::Value> {
    app.desktop
        .chat
        .skill_from_recording(events, note.as_deref())
        .await
        .map_err(text)
}

/// This computer's screen memory: its state, on/off (here only), pause/resume/forget and the applications never read.
#[tauri::command]
fn screen_memory(app: State<'_, App>) -> serde_json::Value {
    app.desktop.screen_memory()
}

#[tauri::command]
fn permission_mode(app: State<'_, App>) -> &'static str {
    app.desktop.permission_mode()
}

#[tauri::command]
fn set_permission_mode(app: State<'_, App>, mode: String) -> Reply<()> {
    app.desktop.set_permission_mode(&mode).map_err(text)
}

#[tauri::command]
fn full_access(app: State<'_, App>) -> bool {
    app.desktop.full_access()
}

#[tauri::command]
fn set_full_access(app: State<'_, App>, on: bool) -> Reply<bool> {
    app.desktop.set_full_access(on).map_err(text)
}

#[tauri::command]
fn model_sharing(app: State<'_, App>) -> Option<bool> {
    app.desktop.model_sharing()
}

#[tauri::command]
fn set_model_sharing(app: State<'_, App>, on: bool) -> Reply<bool> {
    app.desktop.set_model_sharing(on).map_err(text)
}

#[tauri::command]
fn phone_sessions(app: State<'_, App>) -> bool {
    app.desktop.phone_sessions()
}

#[tauri::command]
fn set_phone_sessions(app: State<'_, App>, on: bool) -> Reply<bool> {
    app.desktop.set_phone_sessions(on).map_err(text)
}

#[tauri::command]
fn set_screen_memory(app: State<'_, App>, on: bool) -> Reply<serde_json::Value> {
    app.desktop.set_screen_memory(on).map_err(text)
}

#[tauri::command]
fn screen_memory_action(
    app: State<'_, App>,
    action: String,
    hours: Option<i64>,
    excluded: Option<Vec<String>>,
) -> Reply<serde_json::Value> {
    app.desktop
        .screen_memory_action(&action, hours, excluded)
        .map_err(text)
}

/// An automation's last runs (the phones' history page), with what started each.
#[tauri::command]
async fn automation_runs(app: State<'_, App>, id: u64) -> Reply<serde_json::Value> {
    app.desktop.chat.automation_runs(id).await.map_err(text)
}

/// The projects (Projeler): the phones' code-sync API through this account's session, the encrypted projects' key, and the projects kept on this computer.
#[tauri::command]
async fn code_sync(
    app: State<'_, App>,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Reply<serde_json::Value> {
    app.desktop
        .chat
        .code_sync(&method, &path, body)
        .await
        .map_err(text)
}

#[tauri::command]
fn act_key(app: State<'_, App>) -> Reply<Option<String>> {
    app.desktop.chat.act_key().map_err(text)
}

#[tauri::command]
fn act_key_set(app: State<'_, App>, key: String) -> Reply<()> {
    app.desktop.chat.set_act_key(&key).map_err(text)
}

#[tauri::command]
fn projects_read(app: State<'_, App>) -> Reply<String> {
    app.desktop.chat.projects_read().map_err(text)
}

#[tauri::command]
fn projects_write(app: State<'_, App>, data: String) -> Reply<()> {
    app.desktop.chat.projects_write(&data).map_err(text)
}

/// The Ajanlar list: reminders, routines, watches, jobs, to-dos, goals and helpers.
#[tauri::command]
async fn agents_overview(app: State<'_, App>) -> Reply<serde_json::Value> {
    app.desktop.chat.agents().await.map_err(text)
}

#[tauri::command]
async fn agent_action(
    app: State<'_, App>,
    reference: String,
    action: String,
) -> Reply<serde_json::Value> {
    app.desktop
        .chat
        .agent_action(&reference, &action)
        .await
        .map_err(text)
}

/// The agent chat: bots and groups.
#[tauri::command]
async fn threads_list(app: State<'_, App>) -> Reply<serde_json::Value> {
    app.desktop.chat.threads().await.map_err(text)
}

#[tauri::command]
async fn thread_open(app: State<'_, App>, thread: String) -> Reply<serde_json::Value> {
    app.desktop.chat.thread_open(&thread).await.map_err(text)
}

#[tauri::command]
async fn thread_create(app: State<'_, App>, body: serde_json::Value) -> Reply<serde_json::Value> {
    app.desktop.chat.thread_create(body).await.map_err(text)
}

#[tauri::command]
async fn thread_update(
    app: State<'_, App>,
    thread: String,
    body: serde_json::Value,
) -> Reply<serde_json::Value> {
    app.desktop
        .chat
        .thread_update(&thread, body)
        .await
        .map_err(text)
}

#[tauri::command]
async fn thread_delete(app: State<'_, App>, thread: String) -> Reply<serde_json::Value> {
    app.desktop.chat.thread_delete(&thread).await.map_err(text)
}

#[tauri::command]
async fn thread_stop(app: State<'_, App>, thread: String) -> Reply<serde_json::Value> {
    app.desktop.chat.thread_stop(&thread).await.map_err(text)
}

#[tauri::command]
async fn work_cancel(app: State<'_, App>, task: u64) -> Reply<serde_json::Value> {
    app.desktop.chat.work_cancel(task).await.map_err(text)
}

#[tauri::command]
async fn agent_forget(app: State<'_, App>, id: u64) -> Reply<serde_json::Value> {
    app.desktop.chat.agent_forget(id).await.map_err(text)
}

#[tauri::command]
async fn agent_list(app: State<'_, App>) -> Reply<serde_json::Value> {
    app.desktop.chat.agent_list().await.map_err(text)
}

#[tauri::command]
async fn agent_save(
    app: State<'_, App>,
    id: Option<u64>,
    body: serde_json::Value,
) -> Reply<serde_json::Value> {
    app.desktop.chat.agent_save(id, body).await.map_err(text)
}

#[tauri::command]
async fn agent_remove(app: State<'_, App>, id: u64) -> Reply<serde_json::Value> {
    app.desktop.chat.agent_remove(id).await.map_err(text)
}

/// Starts a message to an agent thread; its answer arrives as `thread` events with this `turn`.
#[tauri::command]
fn thread_send(app: State<'_, App>, turn: String, thread: String, message: String) {
    let desktop = app.desktop.clone();
    tauri::async_runtime::spawn(async move { desktop.thread_send(&turn, &thread, &message).await });
}

#[tauri::command]
async fn chat_messages(app: State<'_, App>, conversation: String) -> Reply<serde_json::Value> {
    app.desktop.chat.messages(&conversation).await.map_err(text)
}

/// This computer's city for a reply that asks where you are (Location permission asked the first time). `None`: refused, off, or not found.
#[tauri::command]
async fn current_city() -> Option<String> {
    tauri::async_runtime::spawn_blocking(|| {
        wiqo_agent::location::current_city(std::time::Duration::from_secs(25))
    })
    .await
    .ok()
    .flatten()
}

#[tauri::command]
async fn continue_location(
    app: State<'_, App>,
    request_id: String,
    city: Option<String>,
) -> Reply<serde_json::Value> {
    app.desktop
        .chat
        .continue_location(&request_id, city.as_deref())
        .await
        .map_err(text)
}

#[tauri::command]
async fn chat_confirm(
    app: State<'_, App>,
    confirmation: serde_json::Value,
    approved: bool,
) -> Reply<serde_json::Value> {
    app.desktop
        .chat_confirm(&confirmation, approved)
        .await
        .map_err(text)
}

#[tauri::command]
fn answer_approval(app: State<'_, App>, id: String, allow: bool) {
    app.desktop.answer_approval(&id, allow);
}

#[tauri::command]
fn working(app: State<'_, App>) -> Vec<wiqo_agent::WorkItem> {
    app.desktop.working()
}

#[tauri::command]
fn show_main_window(handle: AppHandle) {
    show_window(&handle);
}

#[tauri::command]
fn pending_approvals(app: State<'_, App>) -> Vec<wiqo_agent::PendingApproval> {
    app.desktop.pending_approvals()
}

#[tauri::command]
fn hide_panel(handle: AppHandle) {
    if let Some(panel) = handle.get_webview_window(PANEL) {
        let _ = panel.hide();
    }
}

const PANEL: &str = "panel";

/// The corner mascot: a small transparent always-on-top window shown while Wiqo works or waits for a "yes". The permission card itself is in the main window.
fn show_panel(handle: &AppHandle, focus: bool) {
    let panel = match handle.get_webview_window(PANEL) {
        Some(panel) => panel,
        None => {
            let (width, height) = (80.0, 80.0);
            let built = tauri::WebviewWindowBuilder::new(
                handle,
                PANEL,
                tauri::WebviewUrl::App("panel.html".into()),
            )
            .title("Wiqo")
            .inner_size(width, height)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible(false)
            .focused(false)
            .build();
            let Ok(panel) = built else { return };
            if let Ok(Some(monitor)) = panel.primary_monitor() {
                let scale = monitor.scale_factor();
                let size = monitor.size().to_logical::<f64>(scale);
                let _ = panel.set_position(tauri::LogicalPosition::new(
                    size.width - width - 20.0,
                    size.height - height - 90.0,
                ));
            }
            panel
        }
    };
    let _ = panel.show();
    if focus {
        let _ = panel.set_focus();
    }
}

const CURSOR: &str = "cursor";
/// Stops whatever Wiqo is doing on the screen, from anywhere: ⌃⌥Esc, Ctrl+Alt+Esc.
const STOP_SHORTCUT: &str = "ctrl+alt+Escape";

/// Wiqo's own cursor: a window the size of the display, on top of everything, that clicks pass through and that screenshots leave out, so it never lands in what
/// Wiqo reads from the screen. It moves to the display the action is on.
fn cursor_window(handle: &AppHandle) -> Option<tauri::WebviewWindow> {
    if let Some(window) = handle.get_webview_window(CURSOR) {
        return Some(window);
    }
    let window = tauri::WebviewWindowBuilder::new(
        handle,
        CURSOR,
        tauri::WebviewUrl::App("cursor.html".into()),
    )
    .title("Wiqo")
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .always_on_top(true)
    .visible_on_all_workspaces(true)
    .content_protected(true)
    .skip_taskbar(true)
    .resizable(false)
    .focusable(false)
    .focused(false)
    .visible(false)
    .build()
    .ok()?;
    let _ = window.set_ignore_cursor_events(true);
    Some(window)
}

/// Points as the helper gives them to what the window draws in: logical points on macOS, physical pixels on Windows.
fn show_cursor(handle: &AppHandle, event: wiqo_agent::CursorEvent) {
    let Some(window) = cursor_window(handle) else {
        return;
    };
    let mut payload = serde_json::json!({ "action": event.action, "label": event.label });
    if let (Some(x), Some(y)) = (event.x, event.y) {
        let monitors = window.available_monitors().unwrap_or_default();
        let unit = |monitor: &tauri::Monitor| {
            if cfg!(windows) {
                1.0
            } else {
                monitor.scale_factor()
            }
        };
        let holds = |monitor: &&tauri::Monitor| {
            let (position, size) = (monitor.position(), monitor.size());
            let (px, py) = (x * unit(monitor), y * unit(monitor));
            px >= position.x as f64
                && px < position.x as f64 + size.width as f64
                && py >= position.y as f64
                && py < position.y as f64 + size.height as f64
        };
        let Some(monitor) = monitors.iter().find(holds).or_else(|| monitors.first()) else {
            return;
        };
        let _ = window.set_position(*monitor.position());
        let _ = window.set_size(*monitor.size());
        let scale = monitor.scale_factor();
        payload["x"] = ((x * unit(monitor) - monitor.position().x as f64) / scale).into();
        payload["y"] = ((y * unit(monitor) - monitor.position().y as f64) / scale).into();
    }
    let _ = window.show();
    let _ = window.emit_to(CURSOR, "wiqo-cursor", payload);
}

#[tauri::command]
fn hide_cursor(handle: AppHandle) {
    if let Some(window) = handle.get_webview_window(CURSOR) {
        let _ = window.hide();
    }
}

#[tauri::command]
fn stop_work(app: State<'_, App>) {
    app.desktop.stop_work();
}

fn show_window(handle: &AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

#[cfg(target_os = "macos")]
fn tray_icon() -> tauri::image::Image<'static> {
    tauri::include_image!("icons/tray-mac.png")
}

#[cfg(not(target_os = "macos"))]
fn tray_icon() -> tauri::image::Image<'static> {
    tauri::include_image!("icons/32x32.png")
}

fn tray(handle: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(handle, "open", "Wiqo'yu aç", true, None::<&str>)?;
    let stop = MenuItem::with_id(handle, "stop", "Çalışan işi durdur", true, None::<&str>)?;
    let pause = MenuItem::with_id(handle, "pause", "Bağlantıyı durdur", true, None::<&str>)?;
    let quit = MenuItem::with_id(handle, "quit", "Wiqo'dan çık", true, None::<&str>)?;
    let menu = Menu::with_items(
        handle,
        &[
            &open,
            &stop,
            &pause,
            &PredefinedMenuItem::separator(handle)?,
            &quit,
        ],
    )?;
    let pause_item = pause.clone();
    TrayIconBuilder::with_id("wiqo")
        // The menu bar of a Mac is dark more often than not: a white mark there (the other systems keep the app's own icon).
        .icon(tray_icon())
        .tooltip("Wiqo")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "open" => show_window(app),
            "stop" => app.state::<App>().desktop.stop_work(),
            "pause" => {
                let desktop = app.state::<App>().desktop.clone();
                if desktop.is_running() {
                    desktop.disconnect();
                    let _ = pause_item.set_text("Bağlantıyı başlat");
                } else {
                    tauri::async_runtime::spawn(async move {
                        desktop.connect();
                    });
                    let _ = pause_item.set_text("Bağlantıyı durdur");
                }
                let _ = app.emit("wiqo", Event::Phones);
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        })
        .build(handle)?;
    Ok(())
}

/// Looks for a new version at start and every six hours. It only looks: a newer release is announced to the window (`update-available`), which shows a small
/// button; the person decides when to install, so a running task is never cut off (on Windows the installer closes the app).
fn keep_updated(handle: AppHandle) {
    use tauri_plugin_updater::UpdaterExt;
    tauri::async_runtime::spawn(async move {
        loop {
            match handle.updater() {
                Ok(updater) => match updater.check().await {
                    Ok(Some(update)) => {
                        tracing::info!("update {} is available", update.version);
                        if let Ok(mut waiting) = handle.state::<App>().update.lock() {
                            *waiting = Some(update.version.clone());
                        }
                        let _ = handle.emit("update-available", update.version);
                        return;
                    }
                    Ok(None) => {}
                    Err(error) => tracing::info!("update check: {error}"),
                },
                Err(error) => tracing::warn!("updater: {error}"),
            }
            tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
        }
    });
}

/// Logs go to `desktop.log` in the app's data folder (a bundled app has no terminal).
fn start_logging() {
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    match wiqo_agent::log_file() {
        Some(file) => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init(),
        None => tracing_subscriber::fmt().with_env_filter(filter).init(),
    }
}

fn main() {
    start_logging();
    wiqo_agent::diagnostics::install_crash_reporter();
    let desktop = match Desktop::open(None) {
        Ok(desktop) => desktop,
        Err(error) => {
            eprintln!("Wiqo açılamadı: {error}");
            std::process::exit(1);
        }
    };
    let hidden = std::env::args().any(|arg| arg == HIDDEN_ARG) || package::started_by_windows();
    tauri::Builder::default()
        // A second launch (the Dock, Spotlight, a login item) brings up the running Wiqo instead of a rival connection under the same device id.
        .plugin(tauri_plugin_single_instance::init(|handle, args, _cwd| {
            show_window(handle);
            // Windows and Linux hand a `wiqo://` link to the running Wiqo as an argument of a second launch.
            for arg in &args {
                handle_link(handle, arg);
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|handle, _, event| {
                    if event.state() == tauri_plugin_global_shortcut::ShortcutState::Pressed {
                        handle.state::<App>().desktop.stop_work();
                    }
                })
                .build(),
        )
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![HIDDEN_ARG]),
        ))
        .manage(App {
            desktop: desktop.clone(),
            update: Mutex::new(None),
            pairing: Mutex::new(None),
            google_cancel: Arc::new(tokio::sync::Notify::new()),
            ear: ear::Ear::new(desktop.voice_dir()),
            discover_link: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            notify,
            snapshot,
            ui_ota::ui_version,
            adopt_session,
            session_token,
            ui_log,
            skills_list,
            missions_call,
            discover_image,
            take_discover_link,
            skill_action,
            skill_packs,
            record_start,
            record_stop,
            record_cancel,
            recording_since,
            record_to_skill,
            screen_memory,
            set_screen_memory,
            full_access,
            set_full_access,
            permission_mode,
            set_permission_mode,
            model_sharing,
            set_model_sharing,
            phone_sessions,
            set_phone_sessions,
            screen_memory_action,
            start_pairing,
            cancel_pairing,
            remove_phone,
            set_connected,
            stop_work,
            autostart,
            set_autostart,
            answer_approval,
            undo,
            chat_account,
            chat_interrupted,
            sign_in,
            register,
            google_sign_in,
            cancel_google_sign_in,
            forgot_password,
            reset_password,
            profile,
            connectors,
            listen_transcribe,
            voice_model_status,
            voice_model_retry,
            connector_connect,
            academic_verify,
            connector_disconnect,
            connector_access,
            mcp_accept_changes,
            mcp_allow_tools,
            mcp_remove,
            sign_out,
            chat_send,
            chat_cancel,
            chat_conversations,
            agents_overview,
            automation_runs,
            code_sync,
            act_key,
            act_key_set,
            projects_read,
            projects_write,
            agent_action,
            threads_list,
            thread_open,
            thread_create,
            thread_update,
            thread_delete,
            thread_stop,
            work_cancel,
            agent_forget,
            agent_list,
            agent_save,
            agent_remove,
            thread_send,
            chat_messages,
            chat_confirm,
            current_city,
            continue_location,
            artifact_preview,
            artifact_save,
            open_link,
            undo_record,
            symbol,
            working,
            hide_panel,
            hide_cursor,
            pending_approvals,
            show_main_window,
            report_problem,
            unseen_crashes,
            permissions,
            request_permission,
            restart_app,
            pending_update,
            install_update
        ])
        .setup(move |app| {
            ui_ota::watch(app.handle().clone());
            // The window draws the phone app's screens, sized for a hand-held screen; at 86% they match a Mac app's text and controls.
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_zoom(0.86);
            }
            {
                use tauri_plugin_global_shortcut::GlobalShortcutExt;
                // Another app may already hold it; the window's own "İşi durdur" still works, and so does touching the mouse.
                let _ = app.global_shortcut().register(STOP_SHORTCUT);
            }
            let cursor_handle = app.handle().clone();
            wiqo_agent::set_cursor_sink(Box::new(move |event| show_cursor(&cursor_handle, event)));
            tray(app.handle())?;
            login_item::first_launch(app.handle());
            desktop.watch_permissions();
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                let links = app.handle().clone();
                app.deep_link().on_open_url(move |event| {
                    for url in event.urls() {
                        handle_link(&links, url.as_str());
                    }
                });
                if let Ok(Some(urls)) = app.deep_link().get_current() {
                    for url in urls {
                        handle_link(app.handle(), url.as_str());
                    }
                }
            }
            // The Store updates its own package; the built-in updater would only fail on the read-only install folder.
            if !package::is_packaged() {
                keep_updated(app.handle().clone());
            }
            // First launch: the speech model comes down in the background, so the voice is ready when the person first asks for it.
            app.state::<App>().ear.ensure_model(app.handle().clone());
            app.state::<App>().ear.warm();
            if hidden {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }
            // Everything the runtime reports goes to the window as one `wiqo` event stream.
            let handle = app.handle().clone();
            let mut events = desktop.events();
            let sync = desktop.clone();
            tauri::async_runtime::spawn(async move {
                sync.watch_runs().await;
            });
            let phones = desktop.clone();
            tauri::async_runtime::spawn(async move {
                phones.serve_relay().await;
            });
            let front = desktop.clone();
            tauri::async_runtime::spawn(async move {
                front.keep_front_app().await;
            });
            let memory = desktop.clone();
            tauri::async_runtime::spawn(async move {
                memory.keep_screen_memory().await;
            });
            let connected = desktop.clone();
            tauri::async_runtime::spawn(async move {
                connected.restore_connection().await;
                loop {
                    match events.recv().await {
                        Ok(event) => {
                            // A task failed for a missing permission: the window comes up on the permissions screen.
                            match &event {
                                Event::PermissionNeeded { .. } => show_window(&handle),
                                Event::Working { items } if !items.is_empty() => {
                                    show_panel(&handle, false)
                                }
                                Event::Approval { .. } => {
                                    show_panel(&handle, false);
                                    show_window(&handle);
                                }
                                _ => {}
                            }
                            let _ = handle.emit("wiqo", event);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    }
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window hides it: Wiqo keeps answering the phone from the tray.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run({
            let mut context = tauri::generate_context!();
            ui_ota::install(&mut context);
            context
        })
        .expect("Wiqo could not start");
}
