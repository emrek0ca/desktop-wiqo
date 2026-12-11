//! The same personal operations on Windows. Mail, calendar and tasks go through Outlook (classic, the COM one) when it is installed; without it
//! an email becomes a ready draft in the default mail app and an event an .ics file the default calendar opens, and the answer says so instead of
//! claiming it was sent or saved. Notes are text files in Documents\Wiqo Notlar. Windows has no iMessage: a message becomes a WhatsApp draft.
//!
//! Every script is fixed text; the person's words travel as JSON in an environment variable, never inside the script.

use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};

use super::{Complete, Email, Event, Message, Note, Reminder};
use crate::op::{data, error, tool_failure, Done, Result};
use crate::process::run_with_timeout;

/// Runs a fixed PowerShell script with `input` as `$env:WIQO_INPUT`; its last output line is JSON. Exit 3 means Outlook is not there.
fn powershell(
    script: &str,
    input: &Value,
    seconds: u64,
) -> std::result::Result<Value, Option<String>> {
    let prelude = "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.Encoding]::UTF8; $in = $env:WIQO_INPUT | ConvertFrom-Json\n\
        function Outlook { try { $o = New-Object -ComObject Outlook.Application; return $o.GetNamespace('MAPI') } catch { exit 3 } }\n";
    let full = format!("{prelude}{script}");
    let utf16: Vec<u8> = full.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let mut command = crate::process::command(crate::terminal::shell::windows_powershell());
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encoded,
        ])
        .env("WIQO_INPUT", input.to_string());
    let Some(out) = run_with_timeout(command, Duration::from_secs(seconds)) else {
        return Err(Some("timeout".into()));
    };
    if out.status.code() == Some(3) {
        return Err(None);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        return Err(Some(
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(300)
                .collect(),
        ));
    }
    let last = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("null");
    serde_json::from_str(last.trim()).map_err(|_| Some("unreadable output".into()))
}

fn outlook_missing(what: &str) -> wiqo_core::wire::WireError {
    tool_failure(
        "OUTLOOK_REQUIRED",
        format!("Windows'ta {what} için masaüstü Outlook (klasik) gerekiyor; bu bilgisayarda bulunamadı."),
    )
}

fn failed(code: &str, message: &str, detail: Option<String>) -> wiqo_core::wire::WireError {
    match detail {
        Some(detail) if !detail.trim().is_empty() => {
            tool_failure(code, format!("{message} ({})", detail.trim()))
        }
        _ => tool_failure(code, message.to_string()),
    }
}

/// A list from PowerShell's ConvertTo-Json: one item comes back as an object, none as null.
fn items(value: Value) -> Vec<Value> {
    match value {
        Value::Array(list) => list,
        Value::Null => Vec::new(),
        other => vec![other],
    }
}

// ----- messages, mail, notes -----

pub(super) fn send_message(message: &Message) -> Result<Done> {
    let digits: String = message
        .recipient
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    if digits.len() < 7 {
        return Err(tool_failure(
            "MESSAGE_UNAVAILABLE",
            "Windows'ta iMessage yok; mesajı WhatsApp taslağı olarak açabilmem için alıcının telefon numarası gerekiyor.",
        ));
    }
    let mut url = url::Url::parse("whatsapp://send").expect("static url");
    url.query_pairs_mut()
        .append_pair("phone", &digits)
        .append_pair("text", &message.body);
    open::that_detached(url.as_str()).map_err(|_| {
        tool_failure(
            "MESSAGE_UNAVAILABLE",
            "Windows'ta iMessage yok ve WhatsApp masaüstü uygulaması açılamadı.",
        )
    })?;
    Ok(Done::partial(
        tool_failure(
            "MESSAGE_DRAFT_ONLY",
            "Mesaj WhatsApp'ta taslak olarak açıldı; göndermek için Gönder'e basılması gerekiyor.",
        ),
        data(
            "messageDraft",
            json!({ "recipient": message.recipient, "app": "WhatsApp" }),
        ),
    ))
}

const SEND_EMAIL: &str = "$ns = Outlook; $m = $ns.Application.CreateItem(0); $m.To = $in.to; $m.Subject = $in.subject; $m.Body = $in.body; $m.Send(); '\"sent\"'";

pub(super) fn send_email(email: &Email) -> Result<Done> {
    let input = json!({ "to": email.to, "subject": email.subject, "body": email.body });
    match powershell(SEND_EMAIL, &input, 40) {
        Ok(_) => Ok(Done::message(format!(
            "E-posta {} adresine gönderildi.",
            email.to
        ))),
        Err(None) => {
            let mut url = url::Url::parse(&format!("mailto:{}", email.to)).map_err(|_| {
                error(
                    "INVALID_PAYLOAD",
                    "Alıcı e-posta adresi geçersiz.",
                    "validation",
                )
            })?;
            url.query_pairs_mut()
                .append_pair("subject", &email.subject)
                .append_pair("body", &email.body);
            open::that_detached(url.as_str()).map_err(|_| outlook_missing("e-posta göndermek"))?;
            Ok(Done::partial(
                tool_failure("EMAIL_DRAFT_ONLY", "Outlook yok; e-posta varsayılan posta uygulamasında taslak olarak açıldı, göndermek için Gönder'e basılması gerekiyor."),
                data("emailDraft", json!({ "to": email.to, "subject": email.subject })),
            ))
        }
        Err(detail) => Err(failed(
            "EMAIL_SEND_FAILED",
            "E-posta gönderilemedi.",
            detail,
        )),
    }
}

pub(super) fn create_note(note: &Note) -> Result<Done> {
    let documents = dirs::document_dir().unwrap_or_else(crate::fsx::home);
    let mut folder = documents.join("Wiqo Notlar");
    if let Some(name) = note
        .folder_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        folder = folder.join(safe_name(name));
    }
    std::fs::create_dir_all(&folder)
        .map_err(|_| tool_failure("NOTE_SAVE_FAILED", "Not klasörü oluşturulamadı."))?;
    let stem = safe_name(&note.title);
    let mut path = folder.join(format!("{stem}.md"));
    let mut n = 2;
    while path.exists() {
        path = folder.join(format!("{stem} ({n}).md"));
        n += 1;
    }
    std::fs::write(&path, format!("# {}\n\n{}\n", note.title, note.body))
        .map_err(|_| tool_failure("NOTE_SAVE_FAILED", "Not kaydedilemedi."))?;
    Ok(Done::new(
        format!("\"{}\" notu oluşturuldu.", note.title),
        Some(data(
            "note",
            json!({ "title": note.title, "path": path.to_string_lossy() }),
        )),
    ))
}

fn safe_name(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .chars()
        .take(80)
        .collect();
    if cleaned.is_empty() {
        "Not".into()
    } else {
        cleaned
    }
}

// ----- calendar -----

const EVENT_JSON: &str = "function Ev($e) { [pscustomobject]@{ identifier = $e.EntryID; title = $e.Subject; startAt = $e.StartUTC.ToString('o'); endAt = $e.EndUTC.ToString('o'); calendarName = $e.Parent.Name; location = $e.Location } }\n";

const LIST_EVENTS: &str = "$ns = Outlook; $items = $ns.GetDefaultFolder(9).Items; $items.IncludeRecurrences = $true; $items.Sort('[Start]');\n\
    $from = (Get-Date).ToString('g'); $to = (Get-Date).AddDays(14).ToString('g');\n\
    $found = $items.Restrict(\"[Start] >= '$from' AND [Start] <= '$to'\"); $out = @(); foreach ($e in $found) { $out += Ev $e; if ($out.Count -ge 100) { break } }\n\
    ConvertTo-Json -Compress -Depth 3 -InputObject $out";

pub(super) fn list_calendar_events() -> Result<Done> {
    let events = match powershell(&format!("{EVENT_JSON}{LIST_EVENTS}"), &Value::Null, 50) {
        Ok(value) => items(value),
        Err(None) => return Err(outlook_missing("takvimi okumak")),
        Err(detail) => return Err(failed("CALENDAR_READ_FAILED", "Takvim okunamadı.", detail)),
    };
    let message = if events.is_empty() {
        "Önümüzdeki 14 günde etkinlik yok.".to_string()
    } else {
        format!("Önümüzdeki 14 günde {} etkinlik.", events.len())
    };
    Ok(Done::new(message, Some(data("calendarEvents", events))))
}

const CREATE_EVENT: &str = "$ns = Outlook; $folder = $ns.GetDefaultFolder(9);\n\
    if ($in.calendarName) { $named = $folder.Folders | Where-Object { $_.Name -eq $in.calendarName } | Select-Object -First 1; if (-not $named) { throw 'NO_CALENDAR' }; $folder = $named }\n\
    $e = $folder.Items.Add(1); $e.Subject = $in.title; $e.Start = ([datetime]$in.startAt).ToLocalTime(); $e.End = ([datetime]$in.endAt).ToLocalTime();\n\
    if ($in.notes) { $e.Body = $in.notes }; if ($in.location) { $e.Location = $in.location }; $e.Save();\n\
    ConvertTo-Json -Compress -InputObject (Ev $e)";

pub(super) fn create_calendar_event(event: &Event) -> Result<Done> {
    let input = json!({
        "title": event.title, "startAt": event.start_at.to_rfc3339(), "endAt": event.end_at.to_rfc3339(),
        "calendarName": event.calendar_name.as_deref().filter(|name| !name.is_empty()), "notes": event.notes, "location": event.location,
    });
    match powershell(&format!("{EVENT_JSON}{CREATE_EVENT}"), &input, 30) {
        Ok(info) => Ok(Done::new(
            format!("\"{}\" takvime eklendi.", event.title),
            Some(data("calendarEvents", vec![info])),
        )),
        Err(None) => ics_fallback(event),
        Err(detail) => Err(failed(
            "CALENDAR_SAVE_FAILED",
            "Takvim etkinliği kaydedilemedi; takvim adını kontrol edin.",
            detail,
        )),
    }
}

/// Without Outlook: an .ics file opened with the default calendar (Windows' own Calendar or Outlook web import it with one click).
fn ics_fallback(event: &Event) -> Result<Done> {
    let stamp = |time: &chrono::DateTime<chrono::Utc>| time.format("%Y%m%dT%H%M%SZ").to_string();
    let escape = |text: &str| {
        text.replace('\\', "\\\\")
            .replace(';', "\\;")
            .replace(',', "\\,")
            .replace('\n', "\\n")
    };
    let mut body = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Wiqo//TR\r\nBEGIN:VEVENT\r\nUID:{}@wiqo\r\nDTSTAMP:{}\r\nDTSTART:{}\r\nDTEND:{}\r\nSUMMARY:{}\r\n",
        uuid::Uuid::new_v4(), stamp(&chrono::Utc::now()), stamp(&event.start_at), stamp(&event.end_at), escape(&event.title)
    );
    if let Some(location) = event.location.as_deref().filter(|text| !text.is_empty()) {
        body.push_str(&format!("LOCATION:{}\r\n", escape(location)));
    }
    if let Some(notes) = event.notes.as_deref().filter(|text| !text.is_empty()) {
        body.push_str(&format!("DESCRIPTION:{}\r\n", escape(notes)));
    }
    body.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
    let path = std::env::temp_dir().join(format!("wiqo-{}.ics", uuid::Uuid::new_v4()));
    std::fs::write(&path, body).map_err(|_| outlook_missing("takvime etkinlik eklemek"))?;
    open::that_detached(&path).map_err(|_| outlook_missing("takvime etkinlik eklemek"))?;
    Ok(Done::partial(
        tool_failure("CALENDAR_CONFIRM_REQUIRED", "Outlook yok; etkinlik varsayılan takvim uygulamasında açıldı, kaydetmek için onaylanması gerekiyor."),
        data("calendarEvents", vec![json!({ "title": event.title, "startAt": event.start_at.to_rfc3339(), "endAt": event.end_at.to_rfc3339() })]),
    ))
}

// ----- reminders (Outlook tasks) -----

const TASK_JSON: &str = "function Tk($t) { $due = $null; if ($t.DueDate.Year -lt 4000) { $due = $t.DueDate.ToUniversalTime().ToString('o') }; [pscustomobject]@{ identifier = $t.EntryID; title = $t.Subject; dueAt = $due; notes = $(if ($t.Body) { $t.Body } else { $null }); listName = $t.Parent.Name; isCompleted = [bool]$t.Complete } }\n";

const LIST_TASKS: &str = "$ns = Outlook; $cutoff = (Get-Date).AddDays(30); $out = @();\n\
    foreach ($t in $ns.GetDefaultFolder(13).Items.Restrict('[Complete] = False')) { if ($t.DueDate.Year -ge 4000 -or $t.DueDate -le $cutoff) { $out += Tk $t }; if ($out.Count -ge 100) { break } }\n\
    ConvertTo-Json -Compress -Depth 3 -InputObject $out";

pub(super) fn list_reminders() -> Result<Done> {
    let mut reminders = match powershell(&format!("{TASK_JSON}{LIST_TASKS}"), &Value::Null, 50) {
        Ok(value) => items(value),
        Err(None) => return Err(outlook_missing("hatırlatıcıları okumak")),
        Err(detail) => {
            return Err(failed(
                "REMINDERS_READ_FAILED",
                "Hatırlatıcılar okunamadı.",
                detail,
            ))
        }
    };
    reminders.sort_by(|a, b| match (a["dueAt"].as_str(), b["dueAt"].as_str()) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    Ok(Done::new(
        format!("{} açık hatırlatıcı.", reminders.len()),
        Some(data("reminders", reminders)),
    ))
}

const CREATE_TASK: &str = "$ns = Outlook; $folder = $ns.GetDefaultFolder(13);\n\
    if ($in.listName) { $named = $folder.Folders | Where-Object { $_.Name -eq $in.listName } | Select-Object -First 1; if (-not $named) { throw 'NO_LIST' }; $folder = $named }\n\
    $t = $folder.Items.Add(3); $t.Subject = $in.title; if ($in.notes) { $t.Body = $in.notes };\n\
    if ($in.dueAt) { $d = ([datetime]$in.dueAt).ToLocalTime(); $t.DueDate = $d.Date; $t.ReminderSet = $true; $t.ReminderTime = $d }; $t.Save();\n\
    ConvertTo-Json -Compress -InputObject (Tk $t)";

pub(super) fn create_reminder(reminder: &Reminder) -> Result<Done> {
    let input = json!({
        "title": reminder.title, "notes": reminder.notes, "dueAt": reminder.due_at.map(|due| due.to_rfc3339()),
        "listName": reminder.list_name.as_deref().filter(|name| !name.is_empty()),
    });
    match powershell(&format!("{TASK_JSON}{CREATE_TASK}"), &input, 30) {
        Ok(info) => Ok(Done::new(
            format!("\"{}\" hatırlatıcısı eklendi.", reminder.title),
            Some(data("reminders", vec![info])),
        )),
        Err(None) => Err(outlook_missing("hatırlatıcı eklemek")),
        Err(detail) => Err(failed(
            "REMINDER_SAVE_FAILED",
            "Hatırlatıcı kaydedilemedi; liste adını kontrol edin.",
            detail,
        )),
    }
}

const COMPLETE_TASK: &str = "$ns = Outlook; try { $t = $ns.GetItemFromID($in.identifier) } catch { throw 'NOT_FOUND' }; $t.MarkComplete(); $t.Save();\n\
    ConvertTo-Json -Compress -InputObject (Tk $t)";

pub(super) fn complete_reminder(request: &Complete) -> Result<Done> {
    match powershell(
        &format!("{TASK_JSON}{COMPLETE_TASK}"),
        &json!({ "identifier": request.identifier }),
        30,
    ) {
        Ok(info) => Ok(Done::new(
            "Hatırlatıcı tamamlandı.",
            Some(data("reminders", vec![info])),
        )),
        Err(None) => Err(outlook_missing("hatırlatıcıyı tamamlamak")),
        Err(_) => Err(tool_failure(
            "REMINDER_NOT_FOUND",
            "Hatırlatıcı bulunamadı; listeyi yeniden alıp tekrar dene.",
        )),
    }
}
