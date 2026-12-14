//! "Telefona gönder" in one step: the screen, any file or folder, a web address or a piece of text. Each goes up through the computer's own file
//! transfer (computer_files send_to_phone), so what is shown under the answer is what really arrived, never what the model says it sent.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// More than this many, or any folder, goes as one zip: a reply shows each file on its own row.
const SINGLE_FILES: usize = 10;

pub(super) fn definition() -> Value {
    json!({ "type": "function", "function": {
        "name": "send_to_phone",
        "description": "Kullanıcının telefonuna (bu sohbete) içerik gönderir: ekran görüntüsü, resim, video, ses, PDF, belge, arşiv, klasör, internet adresindeki dosya ya da metin. Kullanıcı görmek/almak istediğinde KULLAN. Yalnız bu aracın başarılı sonucundan sonra \"gönderdim\" de.",
        "parameters": { "type": "object", "properties": {
            "screen": { "type": "boolean", "description": "Şu anki ekranın görüntüsünü alıp gönder" },
            "paths": { "type": "array", "items": { "type": "string" }, "description": "Dosya ya da klasör yolları (~ olur). Klasör ve çok dosya tek zip olur" },
            "urls": { "type": "array", "items": { "type": "string" }, "description": "İndirilip gönderilecek http(s) adresleri" },
            "text": { "type": "string", "description": "Dosya olarak gönderilecek içerik (kod, liste, CSV, SVG, HTML...)" },
            "filename": { "type": "string", "description": "text için dosya adı, uzantısıyla (ör. rapor.csv)" }
        } }
    } })
}

/** Where what is made for sending is kept: the person finds it on the computer too. */
fn outbox() -> std::io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| std::io::Error::other("home"))?;
    let folder = PathBuf::from(home).join("Downloads").join("Wiqo");
    std::fs::create_dir_all(&folder)?;
    Ok(folder)
}

fn safe_name(name: &str, fallback: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.');
    let cut: String = cleaned.chars().take(120).collect();
    if cut.is_empty() {
        fallback.into()
    } else {
        cut
    }
}

fn expand(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => PathBuf::from(path),
    }
}

async fn ran(mut command: tokio::process::Command) -> bool {
    command.kill_on_drop(true);
    matches!(
        tokio::time::timeout(Duration::from_secs(180), command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

async fn screenshot(folder: &Path, stamp: &str) -> Result<PathBuf, String> {
    let file = folder.join(format!("Ekran-{stamp}.jpg"));
    let mut command;
    if cfg!(target_os = "macos") {
        command = tokio::process::Command::new("/usr/sbin/screencapture");
        command.args(["-x", "-t", "jpg"]).arg(&file);
    } else {
        command = tokio::process::Command::new("powershell");
        command.args(["-NoProfile", "-Command", "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $b=[System.Windows.Forms.SystemInformation]::VirtualScreen; $i=New-Object System.Drawing.Bitmap $b.Width,$b.Height; [System.Drawing.Graphics]::FromImage($i).CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$b.Size); $i.Save($env:WIQO_SHOT,[System.Drawing.Imaging.ImageFormat]::Jpeg)"]);
        command.env("WIQO_SHOT", &file);
    }
    if ran(command).await && file.is_file() {
        Ok(file)
    } else {
        Err("Ekran görüntüsü alınamadı (Sistem Ayarları > Gizlilik > Ekran Kaydı'nda Wiqo açık mı?).".into())
    }
}

/// A folder, or many files, as one zip. Credential files are left out, as they would be refused one by one.
async fn zipped(paths: &[PathBuf], folder: &Path, stamp: &str) -> Result<PathBuf, String> {
    let name = match paths {
        [only] => safe_name(&only.to_string_lossy(), "Dosyalar"),
        _ => "Dosyalar".into(),
    };
    let target = folder.join(format!("{name}-{stamp}.zip"));
    let mut command =
        tokio::process::Command::new(if cfg!(windows) { "tar" } else { "/usr/bin/zip" });
    if cfg!(windows) {
        command.arg("-a").arg("-cf").arg(&target);
        for path in paths {
            let parent = path.parent().ok_or("Yol okunamadı.")?;
            command
                .arg("-C")
                .arg(parent)
                .arg(path.file_name().ok_or("Yol okunamadı.")?);
        }
    } else {
        // zip keeps the path it is given: each is added from beside itself, one run per item into the same archive.
        for path in paths {
            let mut one = tokio::process::Command::new("/usr/bin/zip");
            one.current_dir(path.parent().ok_or("Yol okunamadı.")?)
                .args(["-r", "-q", "-y"])
                .arg(&target)
                .arg(path.file_name().ok_or("Yol okunamadı.")?)
                .args([
                    "-x",
                    "*.env",
                    "*.env.*",
                    "*/.ssh/*",
                    "*.pem",
                    "*.p12",
                    "*.key.pem",
                    "*/node_modules/*",
                    "*/.git/*",
                ]);
            if !ran(one).await {
                return Err("Klasör sıkıştırılamadı.".into());
            }
        }
        return Ok(target);
    }
    if ran(command).await {
        Ok(target)
    } else {
        Err("Klasör sıkıştırılamadı.".into())
    }
}

async fn downloaded(
    http: &reqwest::Client,
    url: &str,
    folder: &Path,
    stamp: &str,
) -> Result<PathBuf, String> {
    const MAX: u64 = 250 * 1024 * 1024;
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("{url}: yalnız http(s) adresi indirilir."));
    }
    let failed = || format!("{url}: indirilemedi.");
    let mut response = http
        .get(url)
        .timeout(Duration::from_secs(600))
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|_| failed())?;
    if response.content_length().is_some_and(|size| size > MAX) {
        return Err(format!("{url}: 250 MB'tan büyük."));
    }
    let kind = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let last = response
        .url()
        .path()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    let mut name = safe_name(&last, "indirilen");
    if !name.contains('.') {
        let extension = match kind.split(';').next().unwrap_or("").trim() {
            "image/jpeg" => "jpg",
            "image/png" => "png",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "video/mp4" => "mp4",
            "audio/mpeg" => "mp3",
            "application/pdf" => "pdf",
            "text/html" => "html",
            "text/plain" => "txt",
            "application/json" => "json",
            "application/zip" => "zip",
            _ => "bin",
        };
        name = format!("{name}.{extension}");
    }
    let target = folder.join(format!("{stamp}-{name}"));
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() as u64 > MAX {
            return Err(format!("{url}: 250 MB'tan büyük."));
        }
    }
    tokio::fs::write(&target, bytes)
        .await
        .map_err(|_| failed())?;
    Ok(target)
}

/** The files to send for one call, made where they have to be made, and what could not be. */
pub(super) async fn gather(
    http: &reqwest::Client,
    args: &Value,
    stamp: &str,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut files = Vec::new();
    let mut problems = Vec::new();
    let Ok(folder) = outbox() else {
        return (files, vec!["İndirilenler klasörüne yazılamıyor.".into()]);
    };
    let list = |key: &str| -> Vec<String> {
        args[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    if args["screen"] == true {
        match screenshot(&folder, stamp).await {
            Ok(file) => files.push(file),
            Err(why) => problems.push(why),
        }
    }
    let mut given = Vec::new();
    for path in list("paths") {
        let path = expand(&path);
        if path.exists() {
            given.push(path);
        } else {
            problems.push(format!("{}: bulunamadı.", path.display()));
        }
    }
    if given.len() > SINGLE_FILES || given.iter().any(|path| path.is_dir()) {
        match zipped(&given, &folder, stamp).await {
            Ok(file) => files.push(file),
            Err(why) => problems.push(why),
        }
    } else {
        files.extend(given);
    }
    for url in list("urls").into_iter().take(SINGLE_FILES) {
        match downloaded(http, &url, &folder, stamp).await {
            Ok(file) => files.push(file),
            Err(why) => problems.push(why),
        }
    }
    if let Some(text) = args["text"].as_str().filter(|text| !text.is_empty()) {
        let name = safe_name(args["filename"].as_str().unwrap_or(""), "not.txt");
        let target = folder.join(format!("{stamp}-{name}"));
        match tokio::fs::write(&target, text).await {
            Ok(()) => files.push(target),
            Err(_) => problems.push("Metin dosyaya yazılamadı.".into()),
        }
    }
    (files, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_never_leaves_the_outbox() {
        assert_eq!(safe_name("../../etc/passwd", "x"), "passwd");
        assert_eq!(safe_name(".env", "x"), "env");
        assert_eq!(safe_name("", "not.txt"), "not.txt");
    }
}
