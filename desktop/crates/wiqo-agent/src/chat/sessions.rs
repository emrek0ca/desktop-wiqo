//! The chats that run on this computer, as a paired phone sees them: which ones are busy or wait for a yes, and the live events of the one the phone
//! has open (frames.json `sessionWatch`). This computer stays the one that runs them; the phone reads along and answers.
//!
//! Every change goes through one lock into one queue, so a phone gets a snapshot and then each event after it, in order and numbered: a gap in the
//! numbers tells it to ask for a new snapshot.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::mpsc;

/// A phone says it is still reading every 20 seconds; after this long without it nothing more is sent.
const WATCH: Duration = Duration::from_secs(50);
/// How many events of a running turn are kept for a phone that opens the chat in the middle of it. Text pieces are joined, so this is far more than
/// a long task makes.
const KEPT: usize = 400;

struct Turn {
    conversation: String,
    request: String,
    text: String,
    events: Vec<Value>,
}

#[derive(Default)]
struct Inner {
    /// Running turns by their id.
    turns: HashMap<String, Turn>,
    /// Watched chats: until when, and the number of the last frame sent.
    watched: HashMap<String, (Instant, u64)>,
    /// Open questions: approval id → (chat, the event that asked).
    questions: HashMap<String, (String, Value)>,
}

pub struct Sessions {
    inner: Mutex<Inner>,
    out: mpsc::UnboundedSender<Value>,
    queue: Mutex<Option<mpsc::UnboundedReceiver<Value>>>,
}

impl Default for Sessions {
    fn default() -> Self {
        let (out, queue) = mpsc::unbounded_channel();
        Sessions {
            inner: Mutex::default(),
            out,
            queue: Mutex::new(Some(queue)),
        }
    }
}

/// Joins a text piece to the one before it: a snapshot carries the words written so far, not each piece of them.
fn keep(events: &mut Vec<Value>, event: &Value) {
    if event["type"] == "delta" {
        if let Some(last) = events.last_mut().filter(|last| last["type"] == "delta") {
            let joined = format!(
                "{}{}",
                last["text"].as_str().unwrap_or(""),
                event["text"].as_str().unwrap_or("")
            );
            last["text"] = json!(joined);
            return;
        }
    }
    if events.len() >= KEPT {
        events.remove(0);
    }
    events.push(event.clone());
}

impl Sessions {
    /// The frames to send to the phones, in order. Taken once, by the loop that serves the relay.
    pub fn queue(&self) -> Option<mpsc::UnboundedReceiver<Value>> {
        self.queue.lock().expect("sessions queue").take()
    }

    fn send(&self, inner: &mut Inner, conversation: &str, event: Value) {
        let Some((until, seq)) = inner.watched.get_mut(conversation) else {
            return;
        };
        if *until < Instant::now() {
            inner.watched.remove(conversation);
            return;
        }
        *seq += 1;
        let _ = self.out.send(
            json!({ "kind": wiqo_contract::frames::SESSION_EVENT, "conversationId": conversation, "seq": *seq, "event": event }),
        );
    }

    /// False when this chat already has a turn running here: one chat does one thing at a time.
    pub fn begin(&self, turn: &str, request: &str, conversation: &str, text: &str) -> bool {
        let mut inner = self.inner.lock().expect("sessions lock");
        if inner.turns.values().any(|t| t.conversation == conversation) {
            return false;
        }
        inner.turns.insert(
            turn.to_string(),
            Turn {
                conversation: conversation.to_string(),
                request: request.to_string(),
                text: text.to_string(),
                events: Vec::new(),
            },
        );
        self.send(
            &mut inner,
            conversation,
            json!({ "type": "turnStart", "turn": turn, "requestId": request, "text": text }),
        );
        true
    }

    pub fn record(&self, turn: &str, event: &Value) {
        let mut inner = self.inner.lock().expect("sessions lock");
        let Some(running) = inner.turns.get_mut(turn) else {
            return;
        };
        keep(&mut running.events, event);
        let conversation = running.conversation.clone();
        self.send(&mut inner, &conversation, event.clone());
    }

    pub fn end(&self, turn: &str, error: Option<&str>) {
        let mut inner = self.inner.lock().expect("sessions lock");
        if let Some(done) = inner.turns.remove(turn) {
            self.send(
                &mut inner,
                &done.conversation,
                json!({ "type": "turnEnd", "turn": turn, "error": error }),
            );
        }
    }

    /// A step waits for a yes in this chat; `event` is what a watching phone draws.
    pub fn asked(&self, approval: &str, conversation: &str, event: Value) {
        let mut inner = self.inner.lock().expect("sessions lock");
        inner.questions.insert(
            approval.to_string(),
            (conversation.to_string(), event.clone()),
        );
        self.send(&mut inner, conversation, event);
    }

    pub fn answered(&self, approval: &str, approved: bool) {
        let mut inner = self.inner.lock().expect("sessions lock");
        if let Some((conversation, _)) = inner.questions.remove(approval) {
            self.send(
                &mut inner,
                &conversation,
                json!({ "type": "approvalResolved", "approvalId": approval, "approved": approved }),
            );
        }
    }

    /// A phone opened this chat (`fresh`: it needs what happened so far) or says it still reads it.
    pub fn watch(&self, conversation: &str, fresh: bool) {
        let mut inner = self.inner.lock().expect("sessions lock");
        let known = inner
            .watched
            .get(conversation)
            .is_some_and(|(until, _)| *until >= Instant::now());
        let seq = inner.watched.get(conversation).map_or(0, |(_, seq)| *seq);
        inner
            .watched
            .insert(conversation.to_string(), (Instant::now() + WATCH, seq));
        if !fresh && known {
            return;
        }
        let running = inner
            .turns
            .iter()
            .find(|(_, t)| t.conversation == conversation)
            .map(|(id, t)| json!({ "turn": id, "requestId": t.request, "text": t.text, "events": t.events }));
        let questions: Vec<&Value> = inner
            .questions
            .values()
            .filter(|(c, _)| c == conversation)
            .map(|(_, event)| event)
            .collect();
        let _ = self.out.send(json!({
            "kind": wiqo_contract::frames::SESSION_STATE, "conversationId": conversation, "seq": seq,
            "running": running, "approvals": questions,
        }));
    }

    pub fn unwatch(&self, conversation: &str) {
        self.inner
            .lock()
            .expect("sessions lock")
            .watched
            .remove(conversation);
    }

    pub fn forget_watchers(&self) {
        self.inner.lock().expect("sessions lock").watched.clear();
    }

    /// (runs now, waits for a yes)
    pub fn state_of(&self, conversation: &str) -> (bool, bool) {
        let inner = self.inner.lock().expect("sessions lock");
        (
            inner.turns.values().any(|t| t.conversation == conversation),
            inner.questions.values().any(|(c, _)| c == conversation),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(queue: &mut mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
        std::iter::from_fn(|| queue.try_recv().ok()).collect()
    }

    #[test]
    fn a_phone_that_opens_late_gets_what_was_written_then_each_event_in_order() {
        let sessions = Sessions::default();
        let mut queue = sessions.queue().unwrap();
        assert!(sessions.begin("t1", "r1", "c1", "merhaba"));
        assert!(
            !sessions.begin("t2", "r2", "c1", "ikinci"),
            "one turn at a time"
        );
        sessions.record("t1", &json!({ "type": "delta", "text": "Bir " }));
        sessions.record("t1", &json!({ "type": "delta", "text": "iki" }));
        assert!(drain(&mut queue).is_empty(), "nobody watches yet");
        sessions.watch("c1", true);
        sessions.record("t1", &json!({ "type": "delta", "text": " üç" }));
        sessions.end("t1", None);
        let sent = drain(&mut queue);
        assert_eq!(sent[0]["kind"], "sessionState");
        assert_eq!(sent[0]["running"]["events"][0]["text"], "Bir iki");
        assert_eq!(sent[1]["event"]["text"], " üç");
        assert_eq!(sent[1]["seq"], 1);
        assert_eq!(sent[2]["event"]["type"], "turnEnd");
        assert_eq!(sent[2]["seq"], 2);
        assert_eq!(sessions.state_of("c1"), (false, false));
    }

    #[test]
    fn an_open_question_is_in_the_snapshot_and_its_answer_is_told() {
        let sessions = Sessions::default();
        let mut queue = sessions.queue().unwrap();
        sessions.asked(
            "a1",
            "c1",
            json!({ "type": "approval", "approvalId": "a1" }),
        );
        assert_eq!(sessions.state_of("c1"), (false, true));
        sessions.watch("c1", true);
        sessions.watch("c1", false);
        sessions.answered("a1", true);
        let sent = drain(&mut queue);
        assert_eq!(sent.len(), 2, "a renewal sends nothing");
        assert_eq!(sent[0]["approvals"][0]["approvalId"], "a1");
        assert_eq!(sent[1]["event"]["type"], "approvalResolved");
    }
}
