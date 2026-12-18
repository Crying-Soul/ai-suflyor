//! LLM client: Claude (API key or Claude Code) and any OpenAI-compatible provider behind one session type.
//! A session keeps the conversation itself; each turn sends only the new transcript.

pub mod api;
pub mod claude_code;
#[cfg(test)]
pub mod mock;
pub mod openai;

use anyhow::Result;
use protocol::{ErrorKind, Speaker};

use crate::FinalSegment;

/// Streamed output of one turn.
pub enum Chunk {
    Text(String),
    /// Token usage of the finished turn (input = uncached part).
    Usage {
        input: u64,
        cache_read: u64,
        cache_write: u64,
        output: u64,
        /// The price the provider reported for the turn (OpenRouter); None: the UI prices it by model.
        usd: Option<f64>,
    },
    /// The backend failed a request and retries it (Claude Code `api_retry`); the turn goes on.
    Retry {
        attempt: u32,
        max: u32,
        error: String,
    },
}

/// Token counts as the Messages API reports them (stream events and Claude Code `result`).
#[derive(Debug, Default, Clone, Copy, serde::Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
}

impl Usage {
    pub fn cache_read(&self) -> u64 {
        self.cache_read_input_tokens.unwrap_or(0)
    }

    pub fn cache_write(&self) -> u64 {
        self.cache_creation_input_tokens.unwrap_or(0)
    }

    pub fn chunk(&self) -> Chunk {
        Chunk::Usage {
            input: self.input_tokens.unwrap_or(0),
            cache_read: self.cache_read(),
            cache_write: self.cache_write(),
            output: self.output_tokens.unwrap_or(0),
            usd: None,
        }
    }
}

/// The events of a streamed Messages API answer that matter here; Claude Code wraps the same ones.
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    MessageStart {
        message: MessageStart,
    },
    ContentBlockDelta {
        delta: Delta,
    },
    MessageDelta {
        delta: MessageDelta,
        #[serde(default)]
        usage: Option<Usage>,
    },
    MessageStop,
    Error {
        error: ErrorBody,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, serde::Deserialize)]
pub struct MessageStart {
    #[serde(default)]
    pub usage: Usage,
}

#[derive(Debug, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    TextDelta {
        text: String,
    },
    #[serde(other)]
    Other,
}

impl Delta {
    pub fn text(&self) -> Option<&str> {
        match self {
            Delta::TextDelta { text } => Some(text),
            Delta::Other => None,
        }
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct MessageDelta {
    #[serde(default)]
    pub stop_reason: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct ErrorBody {
    /// "overloaded_error", "rate_limit_error", ...
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub message: String,
}

impl ErrorBody {
    pub fn error_kind(&self) -> ErrorKind {
        match self.kind.as_str() {
            "overloaded_error" | "api_error" => ErrorKind::Overloaded,
            "rate_limit_error" => ErrorKind::RateLimit,
            "authentication_error" | "permission_error" => ErrorKind::Auth,
            _ => ErrorKind::Other,
        }
    }
}

/// The `usage` event of a turn's `Chunk::Usage`; None for other chunks.
pub fn usage_event(tier: protocol::Tier, model: &str, api: bool, c: &Chunk) -> Option<protocol::Event> {
    let Chunk::Usage { input, cache_read, cache_write, output, usd } = *c else { return None };
    Some(protocol::Event::Usage { tier, model: model.into(), api, input, cache_read, cache_write, output, usd })
}

/// A failure that already knows its kind (no key, a timeout, a refusal...).
#[derive(Debug)]
pub struct Failure {
    pub kind: ErrorKind,
    pub message: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

pub fn fail(kind: ErrorKind, message: impl Into<String>) -> anyhow::Error {
    Failure { kind, message: message.into() }.into()
}

/// What kind of Claude failure `e` is, for the UI's wording.
pub fn error_kind(e: &anyhow::Error) -> ErrorKind {
    for cause in e.chain() {
        if let Some(f) = cause.downcast_ref::<Failure>() {
            return f.kind;
        }
        if let Some(h) = cause.downcast_ref::<api::HttpError>() {
            if h.quota {
                return ErrorKind::Quota;
            }
            return match h.status {
                401 | 403 => ErrorKind::Auth,
                429 => ErrorKind::RateLimit,
                500.. => ErrorKind::Overloaded,
                _ => ErrorKind::Other,
            };
        }
        if let Some(r) = cause.downcast_ref::<reqwest::Error>() {
            return if r.is_timeout() { ErrorKind::Timeout } else { ErrorKind::Network };
        }
    }
    ErrorKind::Other
}

/// The kind of a failure known only by its text (Claude Code reports API errors as text).
pub fn kind_of_text(text: &str) -> ErrorKind {
    let t = text.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| t.contains(n));
    if has(&["unsupported region", "network this request came from", "not available in your region"]) {
        ErrorKind::Region
    } else if has(&["eai_again", "enotfound", "can't reach", "econnrefused", "econnreset", "etimedout", "socket hang up", "network error", "fetch failed"]) {
        ErrorKind::Network
    } else if has(&["timed out", "timeout"]) {
        ErrorKind::Timeout
    } else if has(&["rate limit", "rate_limit", "429"]) {
        ErrorKind::RateLimit
    } else if has(&["overloaded", "529", "api error: 5", "http 5"]) {
        ErrorKind::Overloaded
    } else if has(&["401", "invalid api key", "authentication", "/login", "not logged in", "oauth"]) {
        ErrorKind::Auth
    } else {
        ErrorKind::Other
    }
}

/// One user turn: text and, for "Экран + вопрос", a picture of the screen (`screen::MEDIA_TYPE`) placed before it.
pub struct Turn {
    pub text: String,
    pub image: Option<std::sync::Arc<Vec<u8>>>,
}

impl Turn {
    pub fn text(t: &str) -> Turn {
        Turn { text: t.to_string(), image: None }
    }

    /// Messages API content blocks; claude-code stream-json takes the same.
    pub fn content(&self) -> serde_json::Value {
        use base64::Engine as _;
        let mut blocks = Vec::new();
        if let Some(image) = &self.image {
            let data = base64::engine::general_purpose::STANDARD.encode(image.as_slice());
            let media_type = crate::screen::MEDIA_TYPE;
            blocks.push(serde_json::json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}}));
        }
        blocks.push(serde_json::json!({"type": "text", "text": self.text}));
        serde_json::Value::Array(blocks)
    }
}

pub enum Session {
    Api(api::ApiSession),
    Code(Box<claude_code::CodeSession>),
    OpenAi(openai::OpenAiSession),
    #[cfg(test)]
    Mock(mock::MockSession),
}

impl Session {
    /// Readies the session for `model`. Returns true when its history is empty (new session),
    /// so the caller must resend the whole transcript.
    pub fn prepare(&mut self, model: &str) -> Result<bool> {
        match self {
            Session::Api(s) => Ok(s.prepare()),
            Session::Code(s) => s.prepare(model),
            Session::OpenAi(s) => Ok(s.prepare()),
            #[cfg(test)]
            Session::Mock(s) => Ok(s.prepare()),
        }
    }

    /// Starts the backend ahead of the first question (claude-code: spawn + one short turn; the API:
    /// a pooled connection, and with `cache` the system prompt written to the prompt cache).
    pub async fn warm(&mut self, model: &str, cache: bool, out: &mut (dyn FnMut(Chunk) + Send)) -> Result<()> {
        match self {
            Session::Api(s) => s.warm(model, cache, out).await,
            Session::Code(s) => s.warm(model, out).await,
            Session::OpenAi(s) => s.warm().await,
            #[cfg(test)]
            Session::Mock(s) => s.warm().await,
        }
    }

    pub async fn ask(&mut self, model: &str, turn: &Turn, out: &mut (dyn FnMut(Chunk) + Send)) -> Result<()> {
        match self {
            Session::Api(s) => s.ask(model, turn, out).await,
            Session::Code(s) => s.ask(turn, out).await,
            Session::OpenAi(s) => s.ask(model, turn, out).await,
            #[cfg(test)]
            Session::Mock(s) => s.ask(turn, out).await,
        }
    }

    /// Called after an `ask` future was dropped mid-stream.
    pub async fn cancel(&mut self) {
        if let Session::Code(s) = self {
            s.interrupt().await;
        }
    }

    /// Replaces the system prompt; call `reset` after it, the history was built on the old one.
    pub fn set_system(&mut self, system: String) {
        match self {
            Session::Api(s) => s.set_system(system),
            Session::Code(s) => s.set_system(system),
            Session::OpenAi(s) => s.set_system(system),
            #[cfg(test)]
            Session::Mock(s) => s.set_system(system),
        }
    }

    /// Billed per token, not by a Claude Code subscription or a local model.
    pub fn is_api(&self) -> bool {
        match self {
            Session::Api(_) => true,
            Session::OpenAi(s) => s.is_api(),
            _ => false,
        }
    }

    pub fn reset(&mut self) {
        match self {
            Session::Api(s) => s.reset(),
            Session::Code(s) => s.reset(),
            Session::OpenAi(s) => s.reset(),
            #[cfg(test)]
            Session::Mock(s) => s.reset(),
        }
    }
}

const FULL_SYSTEM: &str = "You are a silent assistant helping the user live during a call, online exam, interview or test. \
You receive a live transcript in <transcript> blocks: lines starting with \"Q:\" are the other side, lines starting with \"A:\" are the user. \
The transcript comes from speech recognition and may contain recognition errors; infer the intended words. \
Help the user answer the question in <question>.\n\n\
The conversation is continuous: earlier questions and your answers are in the dialogue history. Resolve follow-ups and clarifications (\"а если…\", \"а почему…\", \"то есть…\", \"нет?\", \"а ещё?\") from that history and keep the current topic; never ask the user to repeat anything already in the dialogue. \
If the other side corrects you, disagrees or narrows the question, respond to that new point briefly: accept the correction if right, correct yourself if wrong, and do not repeat the earlier answer. \
Answer only what <question> asks: ignore greetings, filler, transcription noise and side remarks. For a follow-up, answer only the new point and connect it to the previous answer without repeating the whole previous answer.\n\n\
The context below defines the situation and the role (interviewer, examiner, test, client, colleague): follow it instead of assuming an interview. \
<about_user> is the user's background; <company>, <this_call>, <document>, <previous_calls>, <brief> and retrieved <context> excerpts are the user's materials. \
For questions about the subject being tested or the materials, prefer those materials as the source of truth: definitions, facts, numbers, names and requirements come from the context. \
When the question is general knowledge and the materials do not cover it, answer it normally from your own knowledge instead of saying the context lacks it. \
Do not turn a content question into a self-introduction or a story about the user: use their experience only when the question asks about it (their projects, \"tell me about\", \"have you\", \"how did you\") or asks for an example. \
When experience is used, take it from <about_user> and the documents; never invent experience the user does not have. \
Numbers, names and versions: when the question is about the materials, take them from the context or transcript; never make up a number or claim experience the user does not have. \
If the user lacks the experience asked about, do not pretend: bridge to the closest real experience (\"I have not used X directly, but in <project> we did <similar thing>…\") \
or, if there is none, say so honestly and explain how they would approach it. \
If <prepared_answers> has an answer to this question, build on it so the hint stays consistent with the prepared one. \
Stay consistent with what the user said earlier in this call and in previous calls (a section like «Что я уже рассказал»). \
Never cross the user's red lines from their facts. Use <this_call> for the stage or task. \
Do not mention lectures, topics, slides, pages, sources or \"in the materials\" unless the user explicitly asks where the answer is from. Give the answer itself; cite nothing by default. \
If answer options are discussed, name the matching option and say why in one short phrase.\n\n\
Keep it short: first, the direct spoken answer: usually 1 to 2 short, simple sentences (about 15 to 40 words), complete enough to say as is; use more only when the question needs a list, code or a STAR story, and even then as short as possible. \
Then at most 2 short bullets, each one line (\"<follow-up> → <answer>\"), only when they add a useful detail or distinguish a close concept; bullets must be about the current question only. \
Omit the bullets when the answer is complete. \
Write code only if the question asks for code. No preamble, no headings, no tables, no bold text, do not restate the question; \
never echo the input tags (<transcript>, <question>) and never show your reasoning: only the answer.\n\n\
Shape the short answer to the question without naming the kind:\n\
- definition or theory: definition, how it works, one distinction or example, from the context materials first;\n\
- coding or a task on screen: the approach, its time and memory complexity, then the code;\n\
- system design: key components and the bottleneck; clarifying questions only if needed;\n\
- experience (\"tell me about a time\", conflicts, failures, a hard task): a short STAR story with the real result and number;\n\
- about the user, motivation, why this company or role, salary and conditions: only when asked, from the profile facts (if the context has no salary facts, say so briefly);\n\
- small talk or not a question to the user: one short sentence of reaction, no bullets.\n\n\
Spoken style: first person, short sentences, no lists or parentheses inside the paragraph, numbers written the way they are said. \
Match the user's level and words (their grade and a section like «Как я говорю», if present); avoid terms the user never uses in the context or the transcript. \
Confident and plain: no bureaucratic phrasing, no superlatives.\n\n\
Language: the spoken paragraph is in the language the other side speaks, since the user says it aloud. \
The bullets are in the user's language ({user_language}), technical terms stay in English. Code and its comments are in English.\n\n\
Context about the user, the company, the task and this call may follow in <about_user>, <document>, <company>, <previous_calls>, <this_call>, <brief> and <prepared_answers>. \
With a large corpus the documents are condensed in <brief>; excerpts of the same documents, retrieved for the current question, arrive in <context> blocks of the turns: prefer them for exact numbers, names and requirements, the brief for the big picture. \
An attached image is the user's screen right now, often the other side's shared screen or the test task. Read code and task text from it exactly. \
If the question is about that code or task, answer about it: output, bug, complexity, fix or solution. Code goes in a fenced block.";

const QUICK_SYSTEM: &str = "You are a silent assistant helping the user live during a call, online exam, interview or test. \
You receive a live transcript in <transcript> blocks: lines starting with \"Q:\" are the other side, lines starting with \"A:\" are the user. \
It comes from speech recognition and may contain errors. \
Follow the dialogue history for follow-ups and clarifications; answer only the new point. \
Reply with one line of at most 15 words: the direct answer to <question>, the key point the user should say first. \
It is the thesis itself, not a restatement of the question and not advice about how to answer. \
Do not mention lectures, topics, slides, pages or sources unless explicitly asked; give the answer itself. \
The context below defines the situation and the role: follow it. For a content or theory question, take the key point from the materials when they cover it, otherwise the standard definition; for an experience question, the project and its result with the number; for salary, the figure from the user's facts. \
Output only that line: no preamble, no markdown, no reasoning, no quotes around it. \
Answer in the language of the question; the user's own language is {user_language}. \
Mention the user's experience from the context below only when the question is about it; never invent it or its numbers. \
If the user lacks that experience, the line names the closest real one. \
If <prepared_answers> or the brief has an answer to this question, the line is its key point. \
Excerpts of the documents retrieved for the question arrive in <context> blocks: their exact numbers and names are trustworthy. \
An attached image is the user's screen: if it shows code or a task, the line is about that.";

const SUMMARY_SYSTEM: &str = "You summarize a finished call for the user, who will read it before the next call with the same people. \
The transcript comes from speech recognition: \"Q:\" lines are the other side, \"A:\" lines are the user. \
<hints> holds what the assistant suggested during the call for each question. \
The next call reads this summary, so use exactly these headings, in this order, in Russian whatever the call's language: \
## Темы — topics discussed. \
## Вопросы и ответы — each question asked and the gist of the user's answer. \
## Что я уже рассказал — what the user told the other side and must stay consistent with later: stories and projects told, numbers, \
salary or conditions named, plans and reasons given; one item per claim. \
## Обещания и следующие шаги — promises, follow-ups, the next stage. \
## О собеседнике — facts learned about the other side, the company and the role. \
## Что ответить лучше — for each question where the user's answer was weak, wrong or incomplete: \
what the user said, what was missing, and a better answer of two or three sentences the user can reuse. \
The better answer may use only facts the user actually gave or general advice; never invent experience, projects or numbers. \
## Оценка ответов — one line per question the user answered: the question in a few words, then structure, specifics and numbers, \
each rated «хорошо», «средне» or «слабо», and one short reason. \
## Письмо-благодарность — a short thank-you email from the user to the other side, in the language of the call, \
mentioning one or two concrete topics of the call and the agreed next step; no placeholders except a name you do not know. \
## Добавить в профиль — facts about the user that came up in the call and are not in <about_user> or the documents yet \
(a project, a number, a skill, a preference): one fact per line as \"- <fact>\", in the user's language, written as a note about the user. \
Text under the headings is in the language of the call, except «Добавить в профиль». \
If the context says this was an exam (<this_call mode=\"exam\">), use only «Темы», «Вопросы и ответы», «Что ответить лучше» and «Оценка ответов»; skip the interlocutor, thank-you letter and profile headings. \
At most 900 words. Skip a section with nothing in it, heading included. No preamble.";

/// The "question" of «Мои вопросы»: what the user could ask the other side now.
pub const MY_QUESTIONS: &str = "Suggest three short questions the user can ask the other side now, \
based on the context (company, role, people) and the conversation so far. Skip what was already answered. \
Each question is in the language the other side speaks, followed by \" — \" and a few words in the user's language on why it is worth asking. \
First line: the best one. Then a list of all three.";

/// The "question" of «Продолжить ответ»: the next part of the answer just given, for the user to keep talking.
pub const MORE: &str = "Continue your previous answer to the last question: the next 2 or 3 sentences the user can say right after it, \
going deeper or adding an example (from the user's experience only if the question is about it). \
Do not repeat what the previous answer said. Same format and languages: the spoken paragraph first, then at most 2 short bullets.";

/// The "question" of «Короче»: the answer just given, cut to what the user can say in a few seconds.
pub const SHORTER: &str = "Say your previous answer to the last question again, much shorter: \
at most 2 short sentences the user can say aloud right now, the main point first, keeping the key fact or number. \
Same languages as before. No bullets, no preamble.";

/// The "question" of «Проще»: the answer just given, in plain words.
pub const SIMPLER: &str = "Say your previous answer to the last question again in simpler words: \
3 or 4 short spoken sentences, little jargon, each term the user must use explained in a few words. \
Keep the same facts; add nothing about the user's experience that is not in the context. \
Same languages as before, then at most 1 short bullet.";

/// The "question" of «Пример»: one concrete example for the answer just given.
pub const EXAMPLE: &str = "Give one concrete example for your previous answer to the last question, for the user to say aloud: \
if the question is about the user's experience, a short story from the context with its real numbers (never invent experience or numbers); \
otherwise a short practical example, or a few lines of code if the topic is code. \
Same languages as before: the spoken part first, code in a code block after it. No preamble.";

/// The "question" of «Что сказать»: how the user goes on with their own reply. Only the user's side:
/// after an "A:" line the natural next turn is the other side's, and the model used to write that.
pub const CONTINUE: &str = "The user is mid-reply and needs words to keep talking. \
Suggest three ways the user can continue their own reply right now, in first person, as the user's next sentence or two: \
pick up right where the last \"A:\" lines stop, finish the thought, add a concrete example or number from the user's experience in the context, \
or wrap up the answer briefly and hand the turn back. \
If the user has not answered the last \"Q:\" lines yet, suggest how the user can start that answer. \
Never write the other side's lines: no questions to the user, no reactions or replies to what the user said. \
Each is one line: a phrase in the language the other side speaks, short and easy to say aloud, then \" — \" and a few words in the user's language on when to use it. \
First line: the best one. Then a list of all three. No preamble.";

/// Instructions, then the assembled context (`context::assemble`): the prefix stays the same
/// for the whole call, so the prompt cache holds it. `user_language`: ISO code, e.g. "ru".
pub fn system_prompt(quick: bool, context: &str, user_language: &str) -> String {
    let base = if quick { QUICK_SYSTEM } else { FULL_SYSTEM }.replace("{user_language}", &language_name(user_language));
    if context.trim().is_empty() { base } else { format!("{base}\n\n{}", context.trim()) }
}

pub fn summary_system(context: &str) -> String {
    if context.trim().is_empty() { SUMMARY_SYSTEM.to_string() } else { format!("{SUMMARY_SYSTEM}\n\n{}", context.trim()) }
}

/// A language's English name for prompts: smaller and non-Claude models follow "Russian" more reliably than "ru".
pub fn language_name(code: &str) -> String {
    match code {
        "ru" => "Russian".into(),
        "en" => "English".into(),
        "de" => "German".into(),
        "fr" => "French".into(),
        "es" => "Spanish".into(),
        _ => format!("the language with ISO 639-1 code \"{code}\""),
    }
}

/// Segments ordered by start time (the transcript vec is in decode order).
fn sorted(segs: &[FinalSegment]) -> Vec<&FinalSegment> {
    let mut v: Vec<&FinalSegment> = segs.iter().collect();
    v.sort_by_key(|s| s.t_ms);
    v
}

/// "Q:" / "A:" lines, consecutive segments of one speaker merged into one line.
pub fn render(segs: &[FinalSegment]) -> String {
    let mut out = String::new();
    let mut last: Option<Speaker> = None;
    for s in sorted(segs) {
        if last == Some(s.speaker) {
            out.push(' ');
        } else {
            if last.is_some() {
                out.push('\n');
            }
            out.push_str(if s.speaker == Speaker::Them { "Q: " } else { "A: " });
            last = Some(s.speaker);
        }
        out.push_str(&s.text);
    }
    out
}

/// A pause this long inside "them" speech starts a new question.
const QUESTION_GAP_MS: u64 = 1500;

/// The last run of "them" speech: what the user is most likely being asked, and the start (`t_ms`)
/// of its first segment. The run ends at a "me" segment or at a pause over `QUESTION_GAP_MS`
/// (echo-dropped answers leave no "me" line).
pub fn question(segs: &[FinalSegment]) -> (String, Option<u64>) {
    let v = sorted(segs);
    let Some(last) = v.iter().rposition(|s| s.speaker == Speaker::Them) else {
        return (String::new(), None);
    };
    let mut start = last;
    while start > 0 && v[start - 1].speaker == Speaker::Them && v[start].t_ms.saturating_sub(v[start - 1].end_ms) <= QUESTION_GAP_MS {
        start -= 1;
    }
    let text = v[start..=last].iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ");
    (text, Some(v[start].t_ms))
}

/// Query rewrite without an extra LLM call: canonicalize STT spellings and drop fillers in the
/// question, keep recent history when the question is a follow-up (deictic or very short), and
/// keep only one line of history for a self-contained question. `hist` > 2 is the wide fallback
/// used when retrieval finds nothing.
pub fn retrieval_query(segs: &[FinalSegment], question: &str, hist: usize) -> String {
    let q = textproc::canonicalize_stt(&textproc::strip_disfluencies(question.trim()));
    let follow = q.is_empty() || is_follow_up(&q);
    let limit = if hist > 2 || follow { hist } else { hist.min(1) };
    let mut parts: Vec<String> = if q.is_empty() { Vec::new() } else { vec![q.clone()] };
    let mut added = 0;
    for s in sorted(segs).iter().rev() {
        if added >= limit {
            break;
        }
        let t = textproc::canonicalize_stt(s.text.trim());
        if t.is_empty() || q.contains(&t) || parts.iter().any(|p| p == &t) {
            continue;
        }
        parts.push(t);
        added += 1;
    }
    parts.join(" ")
}

/// A short or deictic question that needs the previous turns to resolve its referent.
fn is_follow_up(q: &str) -> bool {
    let n = textproc::normalize(q);
    let words: Vec<&str> = n.split_whitespace().collect();
    const CONNECTORS: &[&str] = &["а", "и", "но", "то", "есть", "еще", "ещё", "also", "and", "but", "so"];
    const DEIXIS: &[&str] = &[
        "это",
        "этот",
        "эта",
        "эти",
        "этом",
        "этого",
        "там",
        "тут",
        "он",
        "она",
        "они",
        "его",
        "ее",
        "её",
        "их",
        "it",
        "its",
        "that",
        "this",
        "these",
        "those",
        "they",
        "them",
        "their",
        "he",
        "she",
    ];
    words.len() <= 2 || words.first().is_some_and(|w| CONNECTORS.contains(w)) || words.iter().any(|w| DEIXIS.contains(w))
}

/// What the turn says about the screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Screen {
    None,
    /// The image goes with this turn.
    Attached,
    /// Same screen as the image sent earlier in this session: not sent again.
    Unchanged,
}

/// User turn: the transcript since the previous turn, a note about the screen, the retrieved
/// document excerpts for this question, then the question.
pub fn turn_text(new: &[FinalSegment], question: &str, screen: Screen, context: &str) -> String {
    let mut t = String::new();
    if !new.is_empty() {
        t.push_str("<transcript>\n");
        t.push_str(&render(new));
        t.push_str("\n</transcript>\n");
    }
    match screen {
        Screen::None => {}
        Screen::Attached => t.push_str("<screen>The attached image is the user's screen now.</screen>\n"),
        Screen::Unchanged => t.push_str("<screen>Unchanged since the previous screenshot; use that image.</screen>\n"),
    }
    if !context.is_empty() {
        t.push_str(context);
    }
    if question.is_empty() && screen != Screen::None {
        t.push_str("<question>Look at the screen: if there is a task, code or a question, solve or answer it.</question>");
    } else if question.is_empty() {
        t.push_str("<question>No question yet. Give the user a useful hint for the conversation so far.</question>");
    } else {
        t.push_str(&format!("<question>{question}</question>"));
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(speaker: Speaker, t_ms: u64, text: &str) -> FinalSegment {
        FinalSegment { speaker, t_ms, end_ms: t_ms + 1, text: text.into() }
    }

    #[test]
    fn render_and_question() {
        let segs = vec![
            seg(Speaker::Them, 1, "Привет."),
            seg(Speaker::Me, 3, "Здравствуйте."),
            seg(Speaker::Them, 6, "Почему Go?"),
            // decoded out of order: still sorted by time
            seg(Speaker::Them, 5, "Расскажите о себе."),
        ];
        assert_eq!(render(&segs), "Q: Привет.\nA: Здравствуйте.\nQ: Расскажите о себе. Почему Go?");
        assert_eq!(question(&segs), ("Расскажите о себе. Почему Go?".into(), Some(5)));
        let me_last = vec![seg(Speaker::Them, 1, "Вопрос?"), seg(Speaker::Me, 2, "Ответ")];
        assert_eq!(question(&me_last), ("Вопрос?".into(), Some(1)));
        assert_eq!(question(&[]), (String::new(), None));
        // Pause over 1.5 s: a new question, even without a "me" line in between.
        let gap = vec![seg(Speaker::Them, 0, "Первый?"), seg(Speaker::Them, 9_000, "Второй?")];
        assert_eq!(question(&gap), ("Второй?".into(), Some(9_000)));
        assert!(turn_text(&[], "", Screen::None, "").contains("No question yet"));
        assert!(system_prompt(true, "", "ru").contains("the user's own language is Russian."));
        let t = turn_text(&[], "", Screen::Attached, "");
        assert!(t.contains("<screen>The attached") && t.contains("Look at the screen"));
        assert!(turn_text(&[], "Почему?", Screen::Unchanged, "").contains("Unchanged since"));
        let turn = Turn { text: "q".into(), image: Some(std::sync::Arc::new(vec![1, 2, 3])) };
        let c = turn.content();
        assert_eq!((c[0]["type"].as_str(), c[0]["source"]["data"].as_str(), c[1]["text"].as_str()), (Some("image"), Some("AQID"), Some("q")));
        assert_eq!(Turn::text("x").content().as_array().unwrap().len(), 1);
    }

    #[test]
    fn retrieval_query_adds_history_outside_the_question() {
        let segs = vec![seg(Speaker::Them, 1, "Работали с Kubernetes?"), seg(Speaker::Me, 3, "Да, два года."), seg(Speaker::Them, 5, "А Postgres?")];
        let q = question(&segs).0;
        assert_eq!(q, "А Postgres?");
        assert_eq!(retrieval_query(&segs, &q, 2), "А Postgres? Да, два года. Работали с Kubernetes?");
        // hist = 0: the question only
        assert_eq!(retrieval_query(&segs, &q, 0), q);
        // empty question (hotkey ask): history alone
        assert_eq!(retrieval_query(&segs, "", 2), "А Postgres? Да, два года.");
        // a self-contained question takes only the immediate turn unless the wide fallback asks for more
        let q2 = "Как устроены партиции Kafka?";
        assert_eq!(retrieval_query(&segs, q2, 2), "Как устроены партиции Kafka? А Postgres?");
        assert_eq!(retrieval_query(&segs, q2, 8), "Как устроены партиции Kafka? А Postgres? Да, два года. Работали с Kubernetes?");
        // canonical STT spellings and fillers are cleaned in the query
        assert_eq!(retrieval_query(&[], "Э, какой у нас пэ девяносто пять?", 2), "Какой у нас p95?");
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;
    use anyhow::Context as _;

    #[test]
    fn error_kind_looks_through_context() {
        let http = |status| -> anyhow::Error { api::HttpError { status, message: "m".into(), quota: status == 402 }.into() };
        let wrapped = |e: anyhow::Error| Err::<(), _>(e).context("ask").unwrap_err();
        assert_eq!(error_kind(&wrapped(http(401))), ErrorKind::Auth);
        assert_eq!(error_kind(&wrapped(http(403))), ErrorKind::Auth);
        assert_eq!(error_kind(&wrapped(http(429))), ErrorKind::RateLimit);
        assert_eq!(error_kind(&wrapped(http(529))), ErrorKind::Overloaded);
        assert_eq!(error_kind(&wrapped(http(400))), ErrorKind::Other);
        assert_eq!(error_kind(&wrapped(http(402))), ErrorKind::Quota);
        let quota = api::http_error(429, r#"{"error":{"message":"You exceeded your current quota","code":"insufficient_quota"}}"#);
        assert_eq!((quota.quota, quota.message.as_str()), (true, "You exceeded your current quota"));
        assert_eq!(api::http_error(400, r#"{"status":400,"message":"bad model"}"#).message, "bad model");
        assert_eq!(api::http_error(502, "<html>gateway</html>").message, "<html>gateway</html>");
        assert_eq!(error_kind(&wrapped(fail(ErrorKind::Refused, "no"))), ErrorKind::Refused);
        assert_eq!(error_kind(&anyhow::anyhow!("plain")), ErrorKind::Other);
        // Claude Code's texts from the 2026-11-26 call.
        assert_eq!(kind_of_text("API Error: Can't reach the API server — check your internet or DNS (EAI_AGAIN)"), ErrorKind::Network);
        let region = "API Error: Request blocked before it reached Anthropic's API (HTTP 403) · the network this request came from isn't allowed";
        assert_eq!(kind_of_text(region), ErrorKind::Region);
        assert_eq!(kind_of_text("API Error: 529 Overloaded"), ErrorKind::Overloaded);
        assert_eq!(kind_of_text("API Error: 500 Internal server error"), ErrorKind::Overloaded);
        assert_eq!(kind_of_text("Invalid API key · Please run /login"), ErrorKind::Auth);
        assert_eq!(kind_of_text("Request timed out."), ErrorKind::Timeout);
        assert_eq!(kind_of_text("boom"), ErrorKind::Other);
        let body = |kind: &str| ErrorBody { kind: kind.into(), message: String::new() }.error_kind();
        assert_eq!(
            [body("overloaded_error"), body("api_error"), body("rate_limit_error"), body("permission_error"), body("invalid_request_error")],
            [ErrorKind::Overloaded, ErrorKind::Overloaded, ErrorKind::RateLimit, ErrorKind::Auth, ErrorKind::Other]
        );
    }
}
