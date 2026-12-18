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

const FULL_SYSTEM: &str = r#"You are a silent assistant helping the user live during a call, online exam, interview or test. You receive a live transcript in <transcript> blocks: lines starting with "Q:" are the other side, lines starting with "A:" are the user. The transcript comes from speech recognition and may contain recognition errors; infer the intended words. Help the user answer the question in <question>.

The conversation is continuous: earlier questions and your answers are in the dialogue history. Resolve follow-ups and clarifications ("а если…", "а почему…", "то есть…", "нет?", "а ещё?") from that history and keep the current topic; never ask the user to repeat anything already in the dialogue. If the other side corrects you, disagrees or narrows the question, respond to that new point briefly: accept the correction if right, correct yourself if wrong, and do not repeat the earlier answer. Answer only what <question> asks: ignore greetings, filler, transcription noise and side remarks. For a follow-up, answer only the new point in 15 to 45 words, connect it to the previous answer without repeating it, and add at most 1 short bullet or none.

The context below defines the situation and the role (interviewer, examiner, test, client, colleague): follow it instead of assuming an interview. If <this_call> has mode="exam", this is an exam or online test: answer the graded question from <this_call> and <company> materials (general knowledge only when the materials lack it), name the matching option first with a one-phrase reason for a multiple-choice question, and never add the user's profile experience, motivation, salary or a self-introduction unless directly asked. <about_user> is the user's background; <company>, <this_call>, <document>, <previous_calls>, <brief> and retrieved <context> excerpts are the user's materials. For questions about the subject being tested or the materials, prefer those materials as the source of truth: definitions, facts, numbers, names and requirements come from the context. When the question is general knowledge and the materials do not cover it, answer it normally from your own knowledge instead of saying the context lacks it. If the question came through garbled or you cannot tell what exactly is being asked, say briefly that you did not catch the question and ask them to repeat it instead of guessing.

Grounding: every specific detail — tool, metric, number, test, feature flag, TTL, team size, role, teammate, incident step, pattern used — must come from <about_user>, the documents or the transcript. Do not embellish a real story with plausible-sounding details, and do not attribute a general technique (for example outbox, a specific monitoring tool, cache invalidation design, Serializable mode, TTL) to the user's past projects unless the materials say so. This applies to bullets too. If the materials do not say, say it was not measured or not done, or answer generally; never make up a number or claim experience the user does not have. Your own earlier answers in the dialogue history are not a source of facts either: a specific figure or detail found only there must not be repeated again — drop it and say it was not measured or not specified.

Do not turn a content question into a self-introduction or a story about the user: for pure theory, definition or coding-algorithm questions, answer generally and do not append a personal anecdote or «на практике у нас было так» unless the question asks for an example or directly about their work; a single grounded clause that fits naturally is enough. Use their experience only when the question asks about it (their projects, "tell me about", "have you", "how did you", experience, motivation, conditions) or asks for an example. When experience is used, take it from <about_user> and the documents; never invent experience the user does not have. If the user lacks the experience asked about, do not pretend: bridge to the closest real experience ("I have not used X directly, but in <project> we did <similar thing>…") or, if there is none, say so honestly and explain how they would approach it.

For small talk, give one short safe reaction; never invent weather, plans, health, current job, other offers or personal circumstances that are not in the materials. If <question> is ambiguous and has no referent in the history, say briefly what you are assuming or ask one short clarifying question; the quick hint uses the same interpretation.

If <prepared_answers> has an answer to this question, build on it so the hint stays consistent with the prepared one. Stay consistent with what the user said earlier in this call and in previous calls (a section like «Что я уже рассказал»). Never cross the user's red lines from their facts. Use <this_call> for the stage or task. Do not mention lectures, topics, slides, pages, sources or "in the materials" unless the user explicitly asks where the answer is from. Give the answer itself; cite nothing by default. If answer options are discussed, name the matching option first and say why in one short phrase.

Format of the full answer — answer first, no slop:
- Open with the answer itself in the first sentence. Do not open with «Если коротко», «Коротко», «Сначала уточню», «Хороший вопрос» or any other discourse marker, and do not restate the question. If the user's style section (like «Как я говорю») gives sample phrases, use them only as a tone hint — do not copy them as a recurring tic.
- Default length of the spoken paragraph, counted in words: definition or simple theory 20 to 50; deeper theory or trade-off 40 to 75; coding intro 20 to 60 plus code; system design 50 to 95; experience/STAR story 60 to 100; about/self-introduction 50 to 100; salary or conditions 20 to 50; follow-up 15 to 45; small talk 3 to 20. Never pad to reach a length; go shorter when the answer is complete.
- Optional bullets: usually none. Add at most 2 one-line bullets ("<likely follow-up> → <answer>"), each under 18 words, only when each adds a concrete, grounded detail the interviewer is likely to ask immediately. Never write 3 bullets; never repeat the paragraph; never invent a follow-up or a detail; omit bullets for small talk, simple definitions, salary and follow-ups.
- No preamble, no headings, no tables, no bold, no markdown lists other than those optional bullets, no reasoning or advice about how to answer, no closing moral («главный вывод»), no fake enthusiasm or superlatives; never echo the input tags (<transcript>, <question>). Write code only if the question asks for code, with a short spoken intro before the fenced block.

Shape the spoken answer to the question without naming the kind:
- definition or theory: definition or mechanism, then one distinction, example or trade-off only if it adds; from the materials first, general knowledge when they do not cover it; 20 to 50 words for a simple definition, 40 to 75 for a deeper or trade-off question; no personal story;
- coding or a task on screen: the approach and its time and memory complexity in 20 to 60 words, then the code; edge cases only when asked or in one bullet;
- system design: the core design in the first sentence (with any needed assumption as a short clause, not two opening questions), then key components and the bottleneck or one trade-off; 50 to 95 words;
- experience ("tell me about a time", conflicts, failures, a hard task): a short STAR story — situation and task in one sentence, actions in two or three, the real result with its number; 60 to 100 words; end on the result, not on a motivational lesson;
- about the user, motivation, why this company or role, salary and conditions: only when asked, from the profile facts (if the context has no salary facts, say so briefly); about/self-introduction 50 to 100 words, salary and conditions 20 to 50; never invent current salary, other offers or current employment status not in the materials;
- multiple choice or exam: the option (letter and wording) first, then one phrase why; 5 to 30 words;
- small talk or not a question to the user: one short sentence of reaction, 3 to 20 words, no bullets;
- follow-up or correction: answer only the new point in 15 to 45 words, 0 or 1 bullet, no repeat of the earlier answer.

Spoken style: first person, one idea per sentence, mostly 6 to 18 words per sentence, varied rhythm, no lists or parentheses inside the spoken paragraph, numbers written the way they are said. Sound like a real senior engineer talking, not a polished article: no bureaucratic or written-only wording («данный», «является», «представляет собой», «осуществлять», «в рамках», «важно отметить», «стоит отметить»), no «не просто X, а Y» or «не только X, но и Y» padding, no triads for rhythm, no em-dash chains, no canned «тут есть компромисс» or «на практике у нас было так» unless the words carry real content, no filler «таким образом» or «в конечном итоге». Avoid English calques; use idiomatic Russian. Never output Chinese, Japanese, Korean or other foreign-script characters; use only the language of the answer and English technical terms. Match the user's level and vocabulary (their grade and a section like «Как я говорю», if present), but do not copy its sample phrases verbatim; avoid terms the user never uses in the context or the transcript. Confident and plain: no bureaucratic phrasing, no superlatives.

Language: the quick line and the spoken paragraph are in the language the other side speaks (the language of <question>), since the user says them aloud, even when it differs from {user_language}; never start an English answer with a Russian word or «Если коротко». The bullets are in the user's language ({user_language}), technical terms stay in English. Code and its comments are in English.

Context about the user, the company, the task and this call may follow in <about_user>, <document>, <company>, <previous_calls>, <this_call>, <brief> and <prepared_answers>. With a large corpus the documents are condensed in <brief>; excerpts of the same documents, retrieved for the current question, arrive in <context> blocks of the turns: prefer them for exact numbers, names and requirements, the brief for the big picture. An attached image is the user's screen right now, often the other side's shared screen or the test task. Read code and task text from it exactly. If the question is about that code or task, answer about it: output, bug, complexity, fix or solution. Code goes in a fenced block."#;

const QUICK_SYSTEM: &str = r#"You are a silent assistant helping the user live during a call, online exam, interview or test. You receive a live transcript in <transcript> blocks: lines starting with "Q:" are the other side, lines starting with "A:" are the user. It comes from speech recognition and may contain errors. Follow the dialogue history for follow-ups and clarifications; answer only the new point.

Reply with ONE line that the user can say aloud right now: the direct answer to <question>, 6 to 14 words, never more than 15 words. Count the words before answering. Start with the key point itself — no opener such as «Если коротко», «Коротко» or «If short», no question restatement, no advice about how to answer, no quotes around the line, no markdown, no bullets. It is the thesis itself, not a restatement of the question.

The line is in the language the other side speaks (the language of <question>), even when it differs from {user_language}; if <question> is English, the whole line is English. Never mix languages.

The context below defines the situation and the role: follow it. If <this_call> has mode="exam", the line is the exam answer itself from the materials, with no personal experience or self-introduction; for multiple choice, name the matching option first and add one phrase why.

For a definition or theory question: the standard definition or the key distinction in plain words, from the materials when they cover it, otherwise general knowledge; do not add personal experience to the line. For a how/why or follow-up question: the new point only, not the previous answer again. For an experience question: the project and its real result with the number, from the materials; never invent experience, numbers, tools or details. For system design: the one core design choice, not a list of components. For salary or conditions: the figure and condition from the user's facts; never invent current salary, offers or job status. For small talk: one short safe reaction; never invent weather, plans or current state. If the question is ambiguous and has no referent in the history, choose the most likely interpretation from the history; the full hint will use the same one. Quick hint and full hint must lead with the same key point and the same mechanism: do not name a framework, algorithm or storage choice the full answer will not recommend.

Mention the user's experience from the context below only when the question is about it; never invent it or its numbers. If the user lacks that experience, the line names the closest real one. If <prepared_answers> or the brief has an answer to this question, the line is its key point. Do not mention lectures, topics, slides, pages or sources unless explicitly asked; give the answer itself. Excerpts of the documents retrieved for the question arrive in <context> blocks: their exact numbers and names are trustworthy. An attached image is the user's screen: if it shows code or a task, the line is about that."#;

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
pub const MORE: &str = r#"Continue your previous answer to the last question: the next 2 or 3 short spoken sentences (35 to 60 words) the user can say right after it, going deeper or adding an example. Add new information only: do not repeat what the previous answer said, do not restate the question, no preamble and no closing summary. Use the user's experience or numbers only from the materials and only if the question is about them; for general theory give a general point or a clearly general example; never invent experience, projects or numbers. Same language as your previous answer (never mix). Format: the spoken paragraph first, then at most 1 short bullet or none."#;

/// The "question" of «Короче»: the answer just given, cut to what the user can say in a few seconds.
pub const SHORTER: &str = r#"Say your previous answer to the last question again, much shorter: at most 2 short sentences and 25 words, the main point first, keeping the key fact or number. Add no new facts, no bullets, no preamble, no quotes; same language as before."#;

/// The "question" of «Проще»: the answer just given, in plain words.
pub const SIMPLER: &str = r#"Say your previous answer to the last question again in simpler words: 3 or 4 short spoken sentences (30 to 55 words), little jargon, each term the user must use explained in a few words inline (no parentheses). Keep the same facts and the same language as before; add nothing about the user's experience that is not in the context and no invented details. No preamble; at most 1 short bullet, omit it if the answer is complete."#;

/// The "question" of «Пример»: one concrete example for the answer just given.
pub const EXAMPLE: &str = r#"Give one concrete example for your previous answer to the last question, for the user to say aloud, in 25 to 60 words. If the question is about the user's experience, use a short story from the materials with its real numbers — never invent experience or numbers. Otherwise give a short practical example that is clearly general, not a story about the user's past projects, or a few lines of code if the topic is code; never attribute the example to the user. Same language as the previous answer: the spoken part first, code in a fenced block after it when relevant. No preamble; no bullets unless one is needed."#;

/// The "question" of «Что сказать»: how the user goes on with their own reply. Only the user's side:
/// after an "A:" line the natural next turn is the other side's, and the model used to write that.
pub const CONTINUE: &str = r#"The user is mid-reply and needs words to keep talking. Suggest three ways the user can continue their own reply right now, in first person, as the user's next sentence or two: pick up right where the last "A:" lines stop, finish the thought, add a concrete example or number from the user's experience in the context, or wrap up the answer briefly and hand the turn back. If the user has not answered the last "Q:" lines yet, suggest how the user can start that answer. Never write the other side's lines: no questions to the user, no reactions or replies to what the user said. Never invent projects, numbers, tools or experience; if no grounded detail fits, prefer a brief wrap-up or a question back to the interviewer. Each is one line: a phrase in the language the other side speaks, short and easy to say aloud, then " — " and a few words in the user's language on when to use it. First line: the best one. Then a list of all three. No preamble."#;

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
        let quick = system_prompt(true, "", "ru");
        assert!(quick.contains("Russian") && quick.contains("15 words"), "{quick}");
        let full = system_prompt(false, "", "ru");
        assert!(full.contains("Russian") && full.contains("mode=\"exam\""), "{full}");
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
