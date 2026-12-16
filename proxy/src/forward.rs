//! Reicht Anfragen unverändert an eine Engine durch und liest dabei die Token-Zahlen mit.

use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Instant,
};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use chrono::{DateTime, Local};
use futures_util::{Stream, StreamExt};
use serde_json::Value;

use crate::{
    db::{Db, Usage},
    engines::Engine,
    recording::{Capture, Recorder},
    routes::engine_error,
    scheduler::Guard,
};

/// Größte Zeile, in der noch als Ganzes nach Token-Zahlen gesucht wird (nicht gestreamte
/// Antworten bestehen aus einer einzigen Zeile, Embeddings können groß sein). Längere Zeilen
/// verlieren ihren Anfang, aber nicht ihr Ende: die Felder stehen am Ende.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Von einer Zeile über MAX_LINE bleibt dieses Ende erhalten.
const TAIL: usize = 64 * 1024;

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    )
}

/// Ob eine Kopfzeile des Clients an die Engine geht. Der Key des Benutzers (auch als x-api-key
/// der Anthropic-API) und die Sitzung der Oberfläche nicht. Ohne Accept-Encoding antwortet die
/// Engine unkomprimiert, sonst läse der Tap keine Token-Zahlen.
fn forwarded_header(name: &HeaderName) -> bool {
    !is_hop_by_hop(name)
        && name != header::AUTHORIZATION
        && name != "x-api-key"
        && name != header::COOKIE
        && name != header::ACCEPT_ENCODING
}

pub struct Forward {
    pub method: Method,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub usage: Usage,
    pub guard: Option<Guard>,
    pub engine: Engine,
    /// Nutzung verbuchen
    pub record: bool,
    /// Die Anfrage wird für Debugging aufgezeichnet.
    pub capture: Option<Capture>,
    pub recorder: Arc<Recorder>,
    /// Die beim Start gezählte Anfrage, solange die Engine nicht geantwortet hat
    pub count: Option<RequestCount>,
}

/// Eine gezählte Anfrage, bis feststeht, dass sie die Engine erreicht. Bricht der Handler ab,
/// bevor die Engine geantwortet hat — etwa weil der Client aufgibt, während die Anfrage in der
/// Warteschlange steht — bucht [`Drop`] sie zurück; sonst zog ein Key auf diesem Weg sein
/// Anfragekontingent leer, ohne dass eine Anfrage die Engine erreichte.
pub struct RequestCount {
    db: Arc<Db>,
    key_id: i64,
    user_id: Option<i64>,
    quota_id: Option<i64>,
    at: DateTime<Local>,
    /// die Engine hat geantwortet; die Anfrage zählt
    delivered: bool,
}

impl RequestCount {
    pub fn new(
        db: Arc<Db>,
        key_id: i64,
        user_id: Option<i64>,
        quota_id: Option<i64>,
        at: DateTime<Local>,
    ) -> Self {
        Self {
            db,
            key_id,
            user_id,
            quota_id,
            at,
            delivered: false,
        }
    }

    /// Die Buchung zurücknehmen, falls die Anfrage die Engine nicht erreicht hat; nur einmal.
    pub fn refund(&mut self) {
        if self.delivered {
            return;
        }
        self.delivered = true;
        if let Err(e) = self
            .db
            .refund_request(self.key_id, self.user_id, self.quota_id, self.at)
        {
            tracing::warn!(
                "{}",
                crate::l!(
                    "Anfrage nicht zurückgebucht: {e:#}",
                    "request not credited back: {e:#}"
                )
            );
        }
    }

    /// Die Engine hat geantwortet; die Anfrage zählt in jedem Fall. Ob ihr Strom vollständig
    /// lief, entscheidet der Tap.
    pub fn mark_delivered(&mut self) {
        self.delivered = true;
    }
}

impl Drop for RequestCount {
    fn drop(&mut self) {
        self.refund();
    }
}

pub async fn forward(http: &reqwest::Client, db: Arc<Db>, mut f: Forward) -> Response {
    let started = Instant::now();
    let mut req = http.request(f.method, &f.url).body(f.body);
    for (name, value) in &f.headers {
        if forwarded_header(name) {
            req = req.header(name, value);
        }
    }

    let mut pending = Unanswered {
        db: f.record.then(|| db.clone()),
        recorder: f.recorder.clone(),
        usage: Some(f.usage),
        capture: f.capture.take(),
        started,
    };
    let resp = req.send().await;
    let (mut usage, capture) = pending.answered();
    let resp = match resp {
        Ok(resp) => {
            // Die Engine hat geantwortet: die Anfrage zählt, ob der Strom später vollständig
            // läuft oder der Client abbricht.
            if let Some(count) = f.count.as_mut() {
                count.mark_delivered();
            }
            resp
        }
        Err(e) => {
            tracing::warn!("{}: {e}", f.url);
            usage.status = StatusCode::BAD_GATEWAY.as_u16();
            usage.duration_ms = started.elapsed().as_millis() as u64;
            // Die Anfrage hat die Engine nie erreicht und zählt deshalb nicht.
            if let Some(count) = f.count.as_mut() {
                count.refund();
            }
            usage.counted_at = None;
            if f.record {
                record(&db, &usage);
            }
            if let Some(capture) = &capture {
                save_capture(&db, &f.recorder, capture, usage.status, true);
            }
            return engine_error(
                f.engine,
                StatusCode::BAD_GATEWAY,
                &crate::tr!("deny.backend_down"),
            );
        }
    };

    let status = resp.status();
    usage.status = status.as_u16();
    let mut builder = Response::builder().status(status);
    for (name, value) in resp.headers() {
        if !is_hop_by_hop(name) {
            builder = builder.header(name, value);
        }
    }
    let tap = Tap {
        inner: Box::pin(resp.bytes_stream()),
        scanner: LineScanner::default(),
        usage,
        started,
        completed: false,
        db: f.record.then_some(db),
        capture,
        recorder: f.recorder,
        _guard: f.guard,
    };
    builder
        .body(Body::from_stream(tap))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Nutzung und Aufzeichnung, solange die Engine nicht geantwortet hat. Bricht der Client vorher
/// ab (bei nicht gestreamten Anfragen während der ganzen Rechenzeit), schreibt [`Drop`] beides
/// als abgebrochen; sonst fehlte die Zeile in der Nutzung, und die Aufzeichnung erreichte ihre
/// Anzahl nie.
struct Unanswered {
    db: Option<Arc<Db>>,
    recorder: Arc<Recorder>,
    usage: Option<Usage>,
    capture: Option<Capture>,
    started: Instant,
}

impl Unanswered {
    /// Die Engine hat geantwortet oder ist nicht erreichbar; ab jetzt schreibt der Aufrufer.
    fn answered(&mut self) -> (Usage, Option<Capture>) {
        (
            self.usage.take().expect("nur einmal beantwortet"),
            self.capture.take(),
        )
    }
}

impl Drop for Unanswered {
    fn drop(&mut self) {
        let (Some(db), Some(mut usage)) = (&self.db, self.usage.take()) else {
            return;
        };
        // Wie bei nginx: der Client hat die Verbindung geschlossen. Die Anfrage zählt nicht,
        // RequestCount bucht sie zurück.
        usage.status = 499;
        usage.aborted = true;
        usage.counted_at = None;
        usage.duration_ms = self.started.elapsed().as_millis() as u64;
        record(db, &usage);
        if let Some(capture) = &self.capture {
            save_capture(db, &self.recorder, capture, usage.status, true);
        }
    }
}

/// Speichert die Anfrage und bucht ihre Token, falls sie gezählt wurde. Bei abgebrochenen
/// Anfragen zählen die Token, die die Engine bis dahin gemeldet hat; meist steht die Zahl erst am
/// Ende, dann zählt nur die Anfrage.
fn record(db: &Db, usage: &Usage) {
    crate::metrics::request(usage);
    if let Err(e) = db.record_usage(usage) {
        tracing::warn!(
            "{}",
            crate::l!(
                "Nutzung nicht gespeichert: {e:#}",
                "usage not stored: {e:#}"
            )
        );
    }
    if let Some(t) = usage.counted_at {
        let (prompt, completion) = (
            usage.prompt_tokens.unwrap_or(0),
            usage.completion_tokens.unwrap_or(0),
        );
        if let Err(e) = db.book_tokens(
            usage.key_id,
            usage.user_id,
            usage.quota_id,
            t,
            prompt,
            completion,
        ) {
            tracing::warn!(
                "{}",
                crate::l!("Token nicht gebucht: {e:#}", "tokens not booked: {e:#}")
            );
        }
    }
}

fn save_capture(db: &Db, recorder: &Recorder, capture: &Capture, status: u16, aborted: bool) {
    let entry = capture.entry(status, aborted);
    if let Err(e) = db.write_recording_entry(capture, &entry, &recorder.cfg, &recorder.vault) {
        tracing::warn!(
            "{}",
            crate::l!(
                "Aufzeichnung {}: Eintrag nicht gespeichert: {e:#}",
                "recording {}: entry not stored: {e:#}",
                capture.recording_id
            )
        );
        if let Err(e) = db.skip_recording_entry(capture, &recorder.cfg) {
            tracing::warn!(
                "{}",
                crate::l!(
                    "Aufzeichnung {}: Platz nicht freigegeben: {e:#}",
                    "recording {}: slot not released: {e:#}",
                    capture.recording_id
                )
            );
        }
    }
}

/// Token-Zahlen eines `usage`-Objekts: OpenAI (`prompt_tokens`, `completion_tokens`) oder
/// Anthropic (`input_tokens`, `output_tokens`). Steht nur eine Summe da, zählt sie als Ausgabe,
/// damit nichts ungezählt bleibt.
fn usage_counts(u: &Value) -> (Option<u64>, Option<u64>) {
    let num = |k: &str| u.get(k).and_then(Value::as_u64);
    let prompt = num("prompt_tokens").or(num("input_tokens"));
    let completion = num("completion_tokens").or(num("output_tokens"));
    match (prompt, completion) {
        (None, None) => (None, num("total_tokens")),
        counts => counts,
    }
}

/// Token-Zahlen einer Zeile, soweit sie welche enthält: OpenAI-Format (`usage`), Anthropic
/// (`usage`, beim Streaming in `message_start` unter `message`), Ollama (`prompt_eval_count`,
/// `eval_count`) und die eigenen Endpunkte von llama-server (`tokens_evaluated`,
/// `tokens_predicted`).
fn token_counts(v: &Value) -> Option<(Option<u64>, Option<u64>)> {
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
    if let Some(u) = v
        .get("usage")
        .or_else(|| v.pointer("/message/usage"))
        .filter(|u| u.is_object())
    {
        return Some(usage_counts(u));
    }
    for (prompt, completion) in [
        ("prompt_eval_count", "eval_count"),
        ("tokens_evaluated", "tokens_predicted"),
    ] {
        if num(v, prompt).is_some() || num(v, completion).is_some() {
            return Some((num(v, prompt), num(v, completion)));
        }
    }
    None
}

/// Leitet den Antwortstrom weiter und sucht zeilenweise nach Token-Zahlen. Wird der Strom
/// beendet oder vom Client abgebrochen, wird die Nutzung verbucht und das Modell freigegeben.
struct Tap {
    inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>,
    scanner: LineScanner,
    usage: Usage,
    started: Instant,
    /// Der Strom ist bis zu seinem Ende gelaufen; sonst hat der Client abgebrochen oder die
    /// Verbindung zur Engine ist abgerissen.
    completed: bool,
    db: Option<Arc<Db>>,
    capture: Option<Capture>,
    recorder: Arc<Recorder>,
    _guard: Option<Guard>,
}

/// Sucht in den Zeilen eines Antwortstroms nach Token-Zahlen. Zeilen über MAX_LINE verlieren
/// ihren Anfang, aber nicht ihr Ende — bei einer großen nicht gestreamten Antwort stehen die
/// Felder am Schluss des Objekts.
#[derive(Default)]
struct LineScanner {
    line: Vec<u8>,
    /// die aktuelle Zeile war länger als das Limit; ihr Anfang fehlt
    overflowed: bool,
    /// Gestreamte Stücke mit Inhalt, aber ohne Token-Zahlen; je eines ist meist ein Token
    chunks: u64,
}

impl LineScanner {
    fn feed(&mut self, chunk: &[u8], usage: &mut Usage) {
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            if self.line.len() + part.len() <= MAX_LINE {
                self.line.extend_from_slice(part);
            } else {
                self.line.extend_from_slice(part);
                let keep = self.line.len().saturating_sub(TAIL);
                self.line.drain(..keep);
                self.overflowed = true;
            }
            if part.ends_with(b"\n") {
                self.take_line(usage);
            }
        }
    }

    /// Die letzte Zeile eines Stroms ohne abschließenden Zeilenumbruch.
    fn finish(&mut self, usage: &mut Usage) {
        if !self.line.is_empty() {
            self.take_line(usage);
        }
    }

    fn take_line(&mut self, usage: &mut Usage) {
        let line = std::mem::take(&mut self.line);
        let overflowed = std::mem::replace(&mut self.overflowed, false);
        if Self::parse(&line, overflowed, usage) {
            self.chunks += 1;
        }
    }

    /// Wertet eine Zeile aus; liefert, ob sie ein Stück Inhalt ohne Token-Zahlen war
    fn parse(raw: &[u8], overflowed: bool, usage: &mut Usage) -> bool {
        // Ollama sendet NDJSON, das OpenAI-Format und llama-server Server-Sent Events ("data: {...}").
        let line = raw.trim_ascii();
        let line = line
            .strip_prefix(b"data:")
            .map(<[u8]>::trim_ascii)
            .unwrap_or(line);
        if !overflowed && line.starts_with(b"{") {
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                return false;
            };
            return match token_counts(&v) {
                Some((prompt, completion)) => {
                    add_counts(usage, prompt, completion);
                    false
                }
                None => is_content_chunk(&v),
            };
        }
        if overflowed {
            // Der Anfang fehlt; die Token-Felder stehen am Ende der Zeile.
            if let Some((prompt, completion)) = tail_counts(line) {
                add_counts(usage, prompt, completion);
            }
        }
        false
    }

    /// Ausgabetoken, wenn die Engine keine gemeldet hat oder der Client vor dem Ende ging: dann
    /// fehlt die Zahl am Ende des Stroms, und ohne Schätzung bliebe die Ausgabe ungezählt.
    fn completion_estimate(&self, usage: &Usage, aborted: bool) -> Option<u64> {
        match usage.completion_tokens {
            Some(n) if !aborted => Some(n),
            reported if self.chunks > 0 => Some(reported.unwrap_or(0).max(self.chunks)),
            reported => reported,
        }
    }
}

/// Ein gestreamtes Stück Ausgabe: OpenAI (`choices` mit `delta` oder `text`), Ollama (`done`
/// noch false), llama-server (`content` mit `stop` false) und Anthropic (`content_block_delta`)
fn is_content_chunk(v: &Value) -> bool {
    if let Some(choices) = v.get("choices").and_then(Value::as_array) {
        return choices
            .iter()
            .any(|c| c.get("delta").is_some() || c.get("text").is_some());
    }
    if v.get("done") == Some(&Value::Bool(false)) {
        return true;
    }
    if v.get("stop") == Some(&Value::Bool(false)) && v.get("content").is_some() {
        return true;
    }
    v.get("type").and_then(Value::as_str) == Some("content_block_delta")
}

fn add_counts(usage: &mut Usage, prompt: Option<u64>, completion: Option<u64>) {
    usage.prompt_tokens = prompt.or(usage.prompt_tokens);
    usage.completion_tokens = completion.or(usage.completion_tokens);
}

/// Token-Zahlen am Ende einer Zeile, die zum Parsen zu lang war: `usage` (OpenAI) steht am
/// Ende des Objekts, `prompt_eval_count`/`eval_count` (Ollama) und `tokens_evaluated`/
/// `tokens_predicted` (llama-server) ebenfalls.
fn tail_counts(line: &[u8]) -> Option<(Option<u64>, Option<u64>)> {
    if let Some(obj) = json_object_after(line, br#""usage""#)
        && let Ok(v) = serde_json::from_slice::<Value>(obj)
    {
        return Some(usage_counts(&v));
    }
    for (prompt, completion) in [
        ("prompt_eval_count", "eval_count"),
        ("tokens_evaluated", "tokens_predicted"),
    ] {
        let find = |key: &str| number_after(line, format!("\"{key}\"").as_bytes());
        let (p, c) = (find(prompt), find(completion));
        if p.is_some() || c.is_some() {
            return Some((p, c));
        }
    }
    None
}

/// Das JSON-Objekt nach dem letzten Vorkommen von `key` an einer Feldstelle, etwa `"usage"` —
/// die echte Nutzung steht in Engines-Antworten zuletzt. Ein Treffer zählt nur, wenn vor dem
/// Schlüssel (bis auf Leerzeichen) `{"` oder `,"` steht: Vorkommen im Modelltext erschiene in
/// den Rohbytes als `\"…\"` und werden so verworfen. Zeichenketten werden beim Klammernzählen
/// beachtet.
fn json_object_after<'a>(hay: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let mut upto = hay.len();
    while let Some(at) = hay[..upto].windows(key.len()).rposition(|w| w == key) {
        if field_position(hay, at) {
            let mut i = at + key.len();
            while i < hay.len() && matches!(hay[i], b' ' | b'\t' | b'\r' | b'\n' | b':') {
                i += 1;
            }
            if i < hay.len() && hay[i] == b'{' {
                let mut depth = 0usize;
                let mut in_str = false;
                let mut esc = false;
                for (j, &b) in hay[i..].iter().enumerate() {
                    if in_str {
                        if esc {
                            esc = false;
                        } else if b == b'\\' {
                            esc = true;
                        } else if b == b'"' {
                            in_str = false;
                        }
                    } else {
                        match b {
                            b'"' => in_str = true,
                            b'{' => depth += 1,
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    return Some(&hay[i..=i + j]);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        upto = at;
    }
    None
}

/// Steht `key` an einer Feldstelle: direkt davor, höchstens durch Leerzeichen getrennt, das
/// öffnende `{"` oder ein `,"`. Ein escapedes `\"` im Modelltext scheidet damit aus.
fn field_position(hay: &[u8], at: usize) -> bool {
    let mut i = at;
    while i > 0 && matches!(hay[i - 1], b' ' | b'\t' | b'\r' | b'\n') {
        i -= 1;
    }
    i > 0 && matches!(hay[i - 1], b'{' | b',')
}

/// Die Zahl nach dem letzten Vorkommen von `key` an einer Feldstelle, etwa `"eval_count"`;
/// nach der Zahl sind nur Leerzeichen, `,`, `}` oder Zeilenende erlaubt. Wie bei
/// json_object_after scheidet ein escapedes Vorkommen im Modelltext aus.
fn number_after(hay: &[u8], key: &[u8]) -> Option<u64> {
    let mut upto = hay.len();
    while let Some(at) = hay[..upto].windows(key.len()).rposition(|w| w == key) {
        if field_position(hay, at) {
            let mut i = at + key.len();
            while i < hay.len() && matches!(hay[i], b' ' | b'\t' | b'\r' | b'\n' | b':') {
                i += 1;
            }
            let start = i;
            while i < hay.len() && hay[i].is_ascii_digit() {
                i += 1;
            }
            if i > start
                && (i == hay.len()
                    || matches!(hay[i], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']'))
            {
                return std::str::from_utf8(&hay[start..i]).ok()?.parse().ok();
            }
        }
        upto = at;
    }
    None
}

impl Stream for Tap {
    type Item = reqwest::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let poll = self.inner.poll_next_unpin(cx);
        match &poll {
            Poll::Ready(Some(Ok(chunk))) => {
                let chunk = chunk.clone();
                let this = &mut *self;
                this.scanner.feed(&chunk, &mut this.usage);
                if let Some(capture) = &mut this.capture {
                    capture.push(&chunk);
                }
            }
            Poll::Ready(None) => self.completed = true,
            _ => {}
        }
        poll
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        self.scanner.finish(&mut self.usage);
        self.usage.duration_ms = self.started.elapsed().as_millis() as u64;
        // Bricht der Client nach dem Chunk mit den Token-Zahlen ab, aber vor dem Ende des
        // Stroms, zählen sie trotzdem: gemeldet ist gemeldet
        self.usage.aborted = !self.completed;
        self.usage.completion_tokens = self
            .scanner
            .completion_estimate(&self.usage, self.usage.aborted);
        if let Some(db) = &self.db {
            record(db, &self.usage);
            if let Some(capture) = &self.capture {
                save_capture(
                    db,
                    &self.recorder,
                    capture,
                    self.usage.status,
                    self.usage.aborted,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::Scope, quota::Period};
    use serde_json::json;

    fn scan(parts: &[&[u8]]) -> Usage {
        let mut scanner = LineScanner::default();
        let mut usage = Usage::default();
        for p in parts {
            scanner.feed(p, &mut usage);
        }
        scanner.finish(&mut usage);
        usage
    }

    /// Ausgabetoken, wie der Tap sie bucht, nachdem diese Stücke beim Client ankamen
    fn estimated(parts: &[&[u8]], aborted: bool) -> Option<u64> {
        let mut scanner = LineScanner::default();
        let mut usage = Usage::default();
        for p in parts {
            scanner.feed(p, &mut usage);
        }
        scanner.finish(&mut usage);
        scanner.completion_estimate(&usage, aborted)
    }

    #[test]
    fn aborted_streams_estimate_their_output() {
        let openai: &[&[u8]] = &[
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Hal\"}}],\"usage\":null}\n\n",
            b"data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}],\"usage\":null}\n\n",
        ];
        assert_eq!(
            estimated(openai, true),
            Some(2),
            "vor dem usage-Chunk abgebrochen"
        );
        let ollama: &[&[u8]] = &[
            b"{\"message\":{\"content\":\"a\"},\"done\":false}\n",
            b"{\"message\":{\"content\":\"b\"},\"done\":false}\n",
            b"{\"message\":{\"content\":\"c\"},\"done\":false}\n",
        ];
        assert_eq!(estimated(ollama, true), Some(3));
        let llama: &[&[u8]] = &[b"data: {\"content\":\"x\",\"stop\":false}\n\n"];
        assert_eq!(estimated(llama, true), Some(1));
        // message_start meldet output_tokens 1; danach kamen drei Stücke
        let anthropic: &[&[u8]] = &[
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7,\"output_tokens\":1}}}\n\n",
            b"data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"a\"}}\n\n",
            b"data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"b\"}}\n\n",
            b"data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"c\"}}\n\n",
        ];
        assert_eq!(estimated(anthropic, true), Some(3));
        // Vollständig gestreamt zählt, was die Engine meldet, auch wenn es weniger Stücke waren
        let complete: &[&[u8]] = &[
            openai[0],
            openai[1],
            b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1}}\n\n",
        ];
        assert_eq!(estimated(complete, false), Some(1));
        assert_eq!(estimated(complete, true), Some(2));
        // Nicht gestreamt: nichts zu schätzen
        assert_eq!(
            estimated(&[b"{\"choices\":[{\"message\":{}}]}"], true),
            None
        );
    }

    #[test]
    fn credentials_stay_with_the_proxy() {
        for name in [
            "authorization",
            "x-api-key",
            "cookie",
            "accept-encoding",
            "host",
        ] {
            assert!(!forwarded_header(&HeaderName::from_static(name)), "{name}");
        }
        for name in ["content-type", "accept", "anthropic-version"] {
            assert!(forwarded_header(&HeaderName::from_static(name)), "{name}");
        }
    }

    #[test]
    fn token_fields_of_all_engines() {
        let openai = json!({ "usage": { "prompt_tokens": 5, "completion_tokens": 3 }, "timings": { "prompt_n": 1 } });
        assert_eq!(
            token_counts(&openai),
            Some((Some(5), Some(3))),
            "usage hat Vorrang vor timings"
        );
        assert_eq!(
            token_counts(&json!({ "usage": null })),
            None,
            "OpenAI-Chunk ohne usage"
        );
        let ollama = json!({ "done": true, "prompt_eval_count": 7, "eval_count": 2 });
        assert_eq!(token_counts(&ollama), Some((Some(7), Some(2))));
        let llama = json!({ "stop": true, "tokens_evaluated": 4, "tokens_predicted": 9, "timings": { "prompt_n": 1 } });
        assert_eq!(token_counts(&llama), Some((Some(4), Some(9))));
        assert_eq!(
            token_counts(&json!({ "content": "Hal", "stop": false })),
            None
        );
    }

    #[test]
    fn anthropic_usage_is_counted() {
        // llama.cpp und Ollama unter /v1/messages: nicht gestreamt ein usage-Objekt mit
        // input_tokens/output_tokens, gestreamt erst message_start, am Ende message_delta
        let whole =
            json!({ "type": "message", "usage": { "input_tokens": 10, "output_tokens": 20 } });
        assert_eq!(token_counts(&whole), Some((Some(10), Some(20))));
        let u = scan(&[
            b"event: message_start\n",
            b"data: {\"type\":\"message_start\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":7,\"output_tokens\":1}}}\n\n",
            b"event: content_block_delta\n",
            b"data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"Hallo\"}}\n\n",
            b"event: message_delta\n",
            b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\n\n",
        ]);
        assert_eq!((u.prompt_tokens, u.completion_tokens), (Some(7), Some(42)));
        // Ollamas /api/chat hat message ohne usage: dort zählen weiter die eigenen Felder
        let ollama =
            json!({ "message": { "content": "x" }, "prompt_eval_count": 3, "eval_count": 4 });
        assert_eq!(token_counts(&ollama), Some((Some(3), Some(4))));
        // Nur eine Summe zählt als Ausgabe
        assert_eq!(
            token_counts(&json!({ "usage": { "total_tokens": 9 } })),
            Some((None, Some(9)))
        );
    }

    #[test]
    fn ordinary_lines_and_sse() {
        let u = scan(&[
            b"data: {\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3}}\n\n",
            b"data: [DONE]\n",
        ]);
        assert_eq!((u.prompt_tokens, u.completion_tokens), (Some(5), Some(3)));
        // letzte Zeile ohne Umbruch (Tap::drop liest sie über finish)
        let u = scan(&[b"{\"done\":true,\"prompt_eval_count\":7,\"eval_count\":2}"]);
        assert_eq!((u.prompt_tokens, u.completion_tokens), (Some(7), Some(2)));
    }

    #[test]
    fn usage_at_the_end_of_an_oversized_line() {
        // Eine nicht gestreamte Antwort ist eine einzige Zeile. War sie länger als MAX_LINE,
        // ging usage früher verloren, weil der Puffer geleert wurde.
        let mut line = b"{\"data\":\"".to_vec();
        line.extend_from_slice(&vec![b'x'; MAX_LINE + 1024]);
        line.extend_from_slice(b"\",\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n");
        let u = scan(&[&line]);
        assert_eq!(
            (u.prompt_tokens, u.completion_tokens),
            (Some(11), Some(7)),
            "OpenAI-usage am Zeilenende"
        );

        // Ollama-NDJSON über MAX_LINE
        let mut line = b"{\"response\":\"".to_vec();
        line.extend_from_slice(&vec![b'y'; MAX_LINE + 512]);
        line.extend_from_slice(b"\",\"done\":true,\"prompt_eval_count\":25,\"eval_count\":8}\n");
        let u = scan(&[&line]);
        assert_eq!((u.prompt_tokens, u.completion_tokens), (Some(25), Some(8)));

        // llama-server
        let mut line = b"{\"content\":\"".to_vec();
        line.extend_from_slice(&vec![b'z'; MAX_LINE + 128]);
        line.extend_from_slice(b"\",\"tokens_evaluated\":4,\"tokens_predicted\":9}\n");
        let u = scan(&[&line]);
        assert_eq!((u.prompt_tokens, u.completion_tokens), (Some(4), Some(9)));
    }

    #[test]
    fn oversized_line_split_into_chunks() {
        let mut line = b"{\"data\":\"".to_vec();
        line.extend_from_slice(&vec![b'x'; MAX_LINE + 1024]);
        line.extend_from_slice(b"\",\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n");
        let mut scanner = LineScanner::default();
        let mut usage = Usage::default();
        for chunk in line.chunks(4096) {
            scanner.feed(chunk, &mut usage);
        }
        scanner.finish(&mut usage);
        assert_eq!(
            (usage.prompt_tokens, usage.completion_tokens),
            (Some(4), Some(2))
        );
    }

    #[test]
    fn tail_finds_nothing_where_none_is() {
        let mut line = b"{\"error\":\"".to_vec();
        line.extend_from_slice(&vec![b'x'; MAX_LINE + 64]);
        line.extend_from_slice(b"\"}\n");
        let u = scan(&[&line]);
        assert_eq!((u.prompt_tokens, u.completion_tokens), (None, None));
        // ein usage-Objekt in einer Zeichenkette zählt nicht, wenn es nicht geschlossen ist
        assert_eq!(tail_counts(b"\"usage\": {\"prompt_tokens\": 1"), None);
    }

    #[test]
    fn broken_json_lines_are_skipped() {
        let u = scan(&[
            b"{kaputt\n",
            b"{\"prompt_eval_count\":3,\"eval_count\":4}\n",
        ]);
        assert_eq!((u.prompt_tokens, u.completion_tokens), (Some(3), Some(4)));
        // Eine kaputte Zeile ist auch kein Stück Ausgabe
        assert_eq!(estimated(&[b"{kaputt\n"], true), None);
    }

    #[test]
    fn tail_object_with_escapes_and_spaces() {
        // Zeichenketten im usage-Objekt mit escapten Anführungszeichen und Klammern, der
        // Schlüssel mit Leerzeichen nach dem Komma
        let usage = br#"{"note":"a\"}b\\","prompt_tokens":3,"completion_tokens":4}"#;
        let line = [&b"x\",\"n\":1, \n  \"usage\": "[..], usage, b"}"].concat();
        let line = line.as_slice();
        assert_eq!(json_object_after(line, br#""usage""#), Some(&usage[..]));
        assert_eq!(tail_counts(line), Some((Some(3), Some(4))));
        // Verschachtelte Objekte im usage-Objekt; ein späteres "usage":null zählt nicht
        let nested = br#"x","usage":{"prompt_tokens":5,"details":{"cached":1},"completion_tokens":6},"usage":null}"#;
        assert_eq!(tail_counts(nested), Some((Some(5), Some(6))));
    }

    #[test]
    fn tail_number_must_be_a_number() {
        // Das letzte Vorkommen ist keine Zahl: das davor gilt
        let line = br#"x","eval_count":7,"extra":{"eval_count":"viele"}}"#;
        assert_eq!(number_after(line, br#""eval_count""#), Some(7));
        assert_eq!(tail_counts(line), Some((None, Some(7))));
        // Ein escaptes Vorkommen im Modelltext danach zählt nicht
        let escaped = br#"x","eval_count":8,"content":"\"eval_count\":99"}"#;
        assert_eq!(number_after(escaped, br#""eval_count""#), Some(8));
        assert_eq!(
            number_after(br#"x","eval_count":12abc}"#, br#""eval_count""#),
            None
        );
    }

    #[test]
    fn model_text_does_not_write_itself_into_the_accounting() {
        // Modelltext erscheint in der Antwort escapend: \"usage\"… — solche Vorkommen dürfen
        // nicht gebucht werden, auch nicht, wenn sie das letzte Vorkommen im behaltenen Ende sind
        let mut line = b"{\"content\":\"".to_vec();
        line.extend_from_slice(&vec![b'x'; MAX_LINE + 64]);
        line.extend_from_slice(b"\\\"usage\\\":{\\\"prompt_tokens\\\":1,\\\"completion_tokens\\\":99999}, \\\"eval_count\\\": 99999\"}\n");
        let u = scan(&[&line]);
        assert_eq!(
            (u.prompt_tokens, u.completion_tokens),
            (None, None),
            "escapter Modelltext zählt nicht"
        );

        // Steht die echte Nutzung danach, findet der Scanner sie trotz des Vorgetäuschten
        let mut line = b"{\"content\":\"".to_vec();
        line.extend_from_slice(&vec![b'x'; MAX_LINE + 64]);
        line.extend_from_slice(b"\\\"usage\\\":{\\\"prompt_tokens\\\":1,\\\"completion_tokens\\\":99999}\",\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":34}}\n");
        let u = scan(&[&line]);
        assert_eq!((u.prompt_tokens, u.completion_tokens), (Some(12), Some(34)));
    }

    #[test]
    fn aborted_stream_books_tokens_already_reported() {
        // Bricht der Client nach dem Chunk mit usage ab, zählen dessen Token; vorher keine
        let db = Db::open(":memory:").unwrap();
        let t = Local::now();
        let tokens = |db: &Db| {
            let c = db
                .usage_of(Scope::Key(7), t)
                .unwrap()
                .into_iter()
                .find(|(p, _)| *p == Period::Total)
                .unwrap()
                .1;
            (c.requests, c.tokens())
        };
        let usage = |prompt, completion| Usage {
            key_id: 7,
            engine: "ollama",
            path: "/api/chat".into(),
            aborted: true,
            prompt_tokens: prompt,
            completion_tokens: completion,
            counted_at: Some(t),
            ..Default::default()
        };
        db.begin_request(7, None, None, t).unwrap().unwrap();
        record(&db, &usage(None, None));
        assert_eq!(tokens(&db), (1, 0), "früh abgebrochen: keine Token bekannt");
        db.begin_request(7, None, None, t).unwrap().unwrap();
        record(&db, &usage(Some(12), Some(30)));
        assert_eq!(tokens(&db), (2, 42), "nach dem usage-Chunk abgebrochen");
    }

    #[test]
    fn request_dropped_before_the_answer_is_recorded() {
        let db = Arc::new(Db::open(":memory:").unwrap());
        let key = std::env::temp_dir().join(format!("omega-forward-{}.key", std::process::id()));
        let vault = Recorder {
            cfg: Default::default(),
            vault: crate::recording::Vault::load_or_create(key.to_str().unwrap()).unwrap(),
        };
        let _ = std::fs::remove_file(&key);
        let recorder = Arc::new(vault);
        let (key_id, _) = db.create_key("system", "k", false, None, None).unwrap();
        let pending = |db: &Arc<Db>| Unanswered {
            db: Some(db.clone()),
            recorder: recorder.clone(),
            usage: Some(Usage {
                key_id,
                engine: "ollama",
                path: "/api/chat".into(),
                counted_at: Some(Local::now()),
                ..Default::default()
            }),
            capture: None,
            started: Instant::now(),
        };
        let rows = |db: &Db| -> Vec<(u16, bool)> {
            let conn = db.conn();
            let mut stmt = conn.prepare("SELECT status, aborted FROM usage").unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        // Der Client gibt auf, während die Engine noch rechnet
        drop(pending(&db));
        assert_eq!(rows(&db), vec![(499, true)]);
        // Hat die Engine geantwortet, schreibt der Aufrufer; der Wächter schweigt
        let mut answered = pending(&db);
        let _ = answered.answered();
        drop(answered);
        assert_eq!(rows(&db).len(), 1);
    }

    #[test]
    fn dropped_request_is_refunded() {
        // Der Weg aus der Prüfung: bricht der Client, während die Anfrage in der
        // Warteschlange steht, fiel die Buchung bisher nicht zurück.
        let db = Arc::new(Db::open(":memory:").unwrap());
        let t = Local::now();
        let requests = |db: &Db| {
            db.usage_of(Scope::Key(7), t)
                .unwrap()
                .into_iter()
                .find(|(p, _)| *p == Period::Total)
                .unwrap()
                .1
                .requests
        };
        db.begin_request(7, Some(3), None, t).unwrap().unwrap();
        assert_eq!(requests(&db), 1);
        drop(RequestCount::new(db.clone(), 7, Some(3), None, t));
        assert_eq!(requests(&db), 0, "Abbruch vor der Antwort bucht zurück");

        // Hat die Engine geantwortet, bleibt die Buchung — der Tap regelt die Token.
        db.begin_request(7, Some(3), None, t).unwrap().unwrap();
        let mut count = RequestCount::new(db.clone(), 7, Some(3), None, t);
        count.mark_delivered();
        drop(count);
        assert_eq!(requests(&db), 1);
        // und refund nach delivered bucht nicht noch einmal zurück
        count = RequestCount::new(db.clone(), 7, Some(3), None, t);
        count.mark_delivered();
        count.refund();
        drop(count);
        assert_eq!(requests(&db), 1);
    }

    /// Datenbank mit Key, Benutzer und einer laufenden Aufzeichnung über `count` Anfragen
    fn recorded(count: u32) -> (Arc<Db>, Arc<Recorder>, i64, i64) {
        let db = Arc::new(Db::open(":memory:").unwrap());
        let file = std::env::temp_dir().join(format!("omega-fwd-{}.key", rand::random::<u64>()));
        let recorder = Arc::new(Recorder {
            cfg: Default::default(),
            vault: crate::recording::Vault::load_or_create(file.to_str().unwrap()).unwrap(),
        });
        let _ = std::fs::remove_file(&file);
        let uid = db
            .create_user("system", "nutzer", None, crate::accounts::Role::User)
            .unwrap();
        let (key_id, _) = db
            .create_key("system", "k", false, None, Some(uid))
            .unwrap();
        let rec = db
            .start_recording("system", key_id, uid, count, &recorder.cfg, &recorder.vault)
            .unwrap();
        (db, recorder, key_id, rec)
    }

    fn capture_for(db: &Db, key_id: i64, rec: i64) -> Capture {
        let (id, seq) = db.reserve_recording(key_id).unwrap().unwrap();
        assert_eq!(id, rec);
        Capture {
            recording_id: rec,
            seq,
            at: Local::now(),
            endpoint: "ollama /api/chat".into(),
            model: Some("m".into()),
            request: br#"{"model":"m"}"#.to_vec(),
            response: Vec::new(),
            limit: 1000,
        }
    }

    fn request(
        url: String,
        db: &Arc<Db>,
        recorder: &Arc<Recorder>,
        (key_id, rec): (i64, i64),
        t: DateTime<Local>,
    ) -> Forward {
        Forward {
            method: Method::POST,
            url,
            headers: HeaderMap::new(),
            body: Bytes::from_static(br#"{"model":"m"}"#),
            usage: Usage {
                key_id,
                engine: "ollama",
                path: "/api/chat".into(),
                counted_at: Some(t),
                ..Default::default()
            },
            guard: None,
            engine: Engine::Ollama,
            record: true,
            capture: Some(capture_for(db, key_id, rec)),
            recorder: recorder.clone(),
            count: Some(RequestCount::new(db.clone(), key_id, None, None, t)),
        }
    }

    fn usage_rows(db: &Db) -> Vec<(u16, bool)> {
        let conn = db.conn();
        let mut stmt = conn.prepare("SELECT status, aborted FROM usage").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn requests(db: &Db, key_id: i64, t: DateTime<Local>) -> u64 {
        db.usage_of(Scope::Key(key_id), t)
            .unwrap()
            .into_iter()
            .find(|(p, _)| *p == Period::Total)
            .unwrap()
            .1
            .requests
    }

    #[tokio::test]
    async fn unreachable_engine_gives_502_and_does_not_count() {
        let (db, recorder, key_id, rec) = recorded(1);
        let t = Local::now();
        db.begin_request(key_id, None, None, t).unwrap().unwrap();
        // Auf diesem Port lauscht niemand
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/chat", free.local_addr().unwrap());
        drop(free);
        let f = request(url, &db, &recorder, (key_id, rec), t);
        let resp = forward(&reqwest::Client::new(), db.clone(), f).await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(usage_rows(&db), [(502, false)]);
        assert_eq!(requests(&db, key_id, t), 0, "zurückgebucht");
        // Die Aufzeichnung hält die gescheiterte Anfrage fest und ist damit vollständig
        let lines = db.recording_lines(rec, &recorder.vault).unwrap();
        let entry: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(
            (entry["status"].as_u64(), entry["aborted"].as_bool()),
            (Some(502), Some(true))
        );
        assert!(db.recording(rec).unwrap().unwrap().ended_at.is_some());
    }

    #[tokio::test]
    async fn client_leaving_before_the_answer_ends_the_capture() {
        let app = axum::Router::new().route(
            "/api/chat",
            axum::routing::post(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                "zu spät"
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (db, recorder, key_id, rec) = recorded(1);
        let t = Local::now();
        db.begin_request(key_id, None, None, t).unwrap().unwrap();
        let f = request(
            format!("http://{addr}/api/chat"),
            &db,
            &recorder,
            (key_id, rec),
            t,
        );
        let http = reqwest::Client::new();
        let gave_up = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            forward(&http, db.clone(), f),
        )
        .await;
        assert!(gave_up.is_err());
        assert_eq!(usage_rows(&db), [(499, true)]);
        assert_eq!(requests(&db, key_id, t), 0, "zurückgebucht");
        let lines = db.recording_lines(rec, &recorder.vault).unwrap();
        let entry: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(
            (entry["status"].as_u64(), entry["aborted"].as_bool()),
            (Some(499), Some(true))
        );
    }

    #[test]
    fn unwritable_capture_still_uses_up_its_slot() {
        // Mit neuem Hauptschlüssel lassen sich laufende Aufzeichnungen nicht mehr schreiben
        let (db, _, key_id, rec) = recorded(1);
        let c = capture_for(&db, key_id, rec);
        let file = std::env::temp_dir().join(format!("omega-fwd-{}.key", rand::random::<u64>()));
        let other = Recorder {
            cfg: Default::default(),
            vault: crate::recording::Vault::load_or_create(file.to_str().unwrap()).unwrap(),
        };
        let _ = std::fs::remove_file(&file);
        save_capture(&db, &other, &c, 200, false);
        let r = db.recording(rec).unwrap().unwrap();
        assert_eq!(r.written, 1);
        assert_eq!(r.end_reason.as_deref(), Some("alle Anfragen aufgezeichnet"));
    }
}
