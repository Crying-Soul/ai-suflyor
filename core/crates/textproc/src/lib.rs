//! Static transcript cleanup: pure functions, no I/O. Applied to every STT result
//! before it reaches the UI or the LLM prompt (fewer tokens, fewer false triggers).

/// Whisper hallucinations on noise/silence (subtitle credits from its training data and
/// short noise fills), compared after normalization. Exact-match phrases:
const HALLUCINATIONS: &[&str] = &[
    "продолжение следует",
    "смотрите продолжение в следующей серии",
    "спасибо за просмотр",
    "thank you for watching",
    "thanks for watching",
    "you",
    "so",
    "смотрите",
    "звук",
];
/// Substrings that never occur in real call speech but do in whisper credits.
const HALLUCINATION_MARKERS: &[&str] = &["dimatorzok", "редактор субтитров", "субтитры сделал", "субтитры создавал", "корректор а егорова"];

/// A run of CJK characters in a Russian/English call is a language misdetection or noise
/// hallucination; a single glitched glyph inside a real sentence must not kill the utterance.
fn cjk_dominant(s: &str) -> bool {
    let (mut cjk, mut all) = (0, 0);
    for c in s.chars() {
        if c.is_alphabetic() {
            all += 1;
            if matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xac00..=0xd7af) {
                cjk += 1;
            }
        }
    }
    all > 0 && cjk * 2 > all
}

/// Pure hesitation sounds. Words with meaning ("ну", "типа", "like") are kept: removing them can change the sense.
const DISFLUENCIES: &[&str] = &["э", "ээ", "эээ", "эм", "эмм", "м", "мм", "ммм", "хм", "uh", "uhh", "um", "umm", "erm", "hmm", "mm", "mhm"];

/// Lowercase, punctuation to spaces, collapsed whitespace.
pub fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn is_hallucination(text: &str) -> bool {
    let n = normalize(text);
    n.is_empty() || HALLUCINATIONS.contains(&n.as_str()) || HALLUCINATION_MARKERS.iter().any(|m| n.contains(m)) || cjk_dominant(text)
}

fn word_key(w: &str) -> String {
    w.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Drops standalone hesitation tokens ("э,", "um...") and fixes the spacing left behind.
pub fn strip_disfluencies(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().filter(|w| !DISFLUENCIES.contains(&word_key(w).as_str())).collect();
    let mut out = words.join(" ");
    // "Э, как это работает" -> ", как это работает" is not possible: punctuation goes with the dropped token.
    if let Some(c) = out.chars().next()
        && c.is_lowercase()
        && text.trim_start().chars().next().is_some_and(char::is_uppercase)
    {
        out = c.to_uppercase().chain(out.chars().skip(1)).collect();
    }
    out
}

/// Collapses a word n-gram (1..=8 words) repeated 3+ times in a row to one occurrence:
/// whisper's decoder loops ("да да да да да", "и потом и потом и потом и потом").
/// Two repeats stay: people do say "да, да".
pub fn collapse_repeats(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = words.iter().map(|w| word_key(w)).collect();
    let mut out: Vec<&str> = Vec::with_capacity(words.len());
    let mut i = 0;
    'outer: while i < words.len() {
        for n in 1..=8.min((words.len() - i) / 3) {
            let same = |a: usize, b: usize| (0..n).all(|k| !keys[a + k].is_empty() && keys[a + k] == keys[b + k]);
            let mut reps = 1;
            while i + (reps + 1) * n <= words.len() && same(i, i + reps * n) {
                reps += 1;
            }
            if reps >= 3 {
                // Keep the last copy: it carries the final punctuation.
                out.extend_from_slice(&words[i + (reps - 1) * n..i + reps * n]);
                i += reps * n;
                continue 'outer;
            }
        }
        out.push(words[i]);
        i += 1;
    }
    out.join(" ")
}

/// Rewrites words that match a glossary term case-insensitively to the glossary spelling
/// ("postgresql" -> "PostgreSQL"). Multi-word terms are matched as a whole.
pub fn apply_glossary(text: &str, glossary: &[String]) -> String {
    if glossary.is_empty() {
        return text.to_string();
    }
    let terms: Vec<(Vec<String>, Vec<&str>)> = glossary
        .iter()
        .map(|t| (t.split_whitespace().map(word_key).collect::<Vec<_>>(), t.split_whitespace().collect::<Vec<_>>()))
        .filter(|(k, _)| !k.is_empty() && k.iter().all(|w| !w.is_empty()))
        .collect();
    let words: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = words.iter().map(|w| word_key(w)).collect();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut i = 0;
    'outer: while i < words.len() {
        for (tk, tw) in &terms {
            if i + tk.len() <= words.len() && keys[i..i + tk.len()] == tk[..] {
                for (j, canon) in tw.iter().enumerate() {
                    out.push(replace_core(words[i + j], canon));
                }
                i += tk.len();
                continue 'outer;
            }
        }
        out.push(words[i].to_string());
        i += 1;
    }
    out.join(" ")
}

/// Replaces the alphanumeric core of `word` with the core of `canon`, keeping surrounding punctuation.
fn replace_core(word: &str, canon: &str) -> String {
    let start = word.find(|c: char| c.is_alphanumeric()).unwrap_or(0);
    let end = word.rfind(|c: char| c.is_alphanumeric()).map_or(word.len(), |i| i + word[i..].chars().next().unwrap().len_utf8());
    let canon_core: String = canon.chars().filter(|c| c.is_alphanumeric()).collect();
    // Only a pure case/punctuation difference is rewritten; this keeps "c++" and similar intact.
    if word[start..end].chars().filter(|c| c.is_alphanumeric()).count() != canon_core.chars().count() {
        return word.to_string();
    }
    format!("{}{}{}", &word[..start], canon.trim_matches(|c: char| !c.is_alphanumeric()), &word[end..])
}

/// Spoken metric, acronym and product spellings that Whisper writes as words or Russian
/// phonetic forms. Keys are space-separated [`word_key`] tokens, longest first.
const STT_CANON: &[(&str, &str)] = &[
    ("а ш т и т и п и э с", "HTTPS"),
    ("аш ти ти пи эс", "HTTPS"),
    ("аш ти ти пи", "HTTP"),
    ("p ninety five", "p95"),
    ("p ninety nine", "p99"),
    ("p fifty", "p50"),
    ("p ninety", "p90"),
    ("пэ девяносто пять", "p95"),
    ("пи девяносто пять", "p95"),
    ("п девяносто пять", "p95"),
    ("пэ девяносто девять", "p99"),
    ("пи девяносто девять", "p99"),
    ("пэ девяносто", "p90"),
    ("пи девяносто", "p90"),
    ("пэ пятьдесят", "p50"),
    ("пи пятьдесят", "p50"),
    ("п пятьдесят", "p50"),
    ("queue one", "Q1"),
    ("queue two", "Q2"),
    ("queue three", "Q3"),
    ("queue four", "Q4"),
    ("q one", "Q1"),
    ("q two", "Q2"),
    ("q three", "Q3"),
    ("q four", "Q4"),
    ("кью один", "Q1"),
    ("кью два", "Q2"),
    ("кью три", "Q3"),
    ("кью четыре", "Q4"),
    ("ку один", "Q1"),
    ("ку два", "Q2"),
    ("ку три", "Q3"),
    ("ку четыре", "Q4"),
    ("актив рекорд", "Active Record"),
    ("эктив рекорд", "Active Record"),
    ("active record", "Active Record"),
    ("node js", "Node.js"),
    ("си ай си ди", "CI/CD"),
    ("ci cd", "CI/CD"),
    ("рест апи", "REST API"),
    ("rest api", "REST API"),
    ("граф кью эл", "GraphQL"),
    ("графкьюэл", "GraphQL"),
    ("май эс кью эл", "MySQL"),
    ("эс кью эл", "SQL"),
    ("а п и", "API"),
    ("эй пи ай", "API"),
    ("ай ди эф ноль", "IDEF0"),
    ("айдиэф ноль", "IDEF0"),
    ("айдеф ноль", "IDEF0"),
    ("идеф ноль", "IDEF0"),
    ("джава скрипт", "JavaScript"),
    ("тайп скрипт", "TypeScript"),
    ("апи", "API"),
    ("постгрес", "PostgreSQL"),
    ("постгреса", "PostgreSQL"),
    ("постгресе", "PostgreSQL"),
    ("постгресу", "PostgreSQL"),
    ("постгресом", "PostgreSQL"),
    ("постгресли", "PostgreSQL"),
    ("кафка", "Kafka"),
    ("кафки", "Kafka"),
    ("кафке", "Kafka"),
    ("кафку", "Kafka"),
    ("кафкой", "Kafka"),
    ("кубернетес", "Kubernetes"),
    ("кубернетеса", "Kubernetes"),
    ("кубернетесе", "Kubernetes"),
    ("кубернетис", "Kubernetes"),
    ("докер", "Docker"),
    ("докера", "Docker"),
    ("докере", "Docker"),
    ("джаваскрипт", "JavaScript"),
    ("джаваскрипта", "JavaScript"),
    ("тайпскрипт", "TypeScript"),
    ("тайпскрипта", "TypeScript"),
    ("реакт", "React"),
    ("реакта", "React"),
    ("нжинкс", "nginx"),
    ("энжинкс", "nginx"),
    ("линукс", "Linux"),
    ("гитхаб", "GitHub"),
    ("постман", "Postman"),
    ("сваггер", "Swagger"),
    ("api", "API"),
    ("sql", "SQL"),
    ("http", "HTTP"),
    ("https", "HTTPS"),
    ("json", "JSON"),
    ("yaml", "YAML"),
    ("xml", "XML"),
    ("grpc", "gRPC"),
    ("graphql", "GraphQL"),
    ("oauth", "OAuth"),
    ("jwt", "JWT"),
    ("html", "HTML"),
    ("css", "CSS"),
    ("idef0", "IDEF0"),
    ("p95", "p95"),
    ("q2", "Q2"),
    ("q1", "Q1"),
    ("q3", "Q3"),
    ("q4", "Q4"),
    ("kubernetes", "Kubernetes"),
    ("postgresql", "PostgreSQL"),
    ("mysql", "MySQL"),
    ("javascript", "JavaScript"),
    ("typescript", "TypeScript"),
    ("github", "GitHub"),
    ("docker", "Docker"),
    ("kafka", "Kafka"),
    ("redis", "Redis"),
    ("linux", "Linux"),
    ("nginx", "nginx"),
    ("webpack", "Webpack"),
    ("react", "React"),
    ("java", "Java"),
];

struct Canon {
    key: Vec<String>,
    out: &'static str,
}

fn canon_table() -> &'static [Canon] {
    use std::sync::OnceLock;
    static TABLE: OnceLock<Vec<Canon>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut v: Vec<Canon> = STT_CANON.iter().map(|(k, out)| Canon { key: k.split_whitespace().map(str::to_string).collect(), out }).collect();
        v.sort_by(|a, b| b.key.len().cmp(&a.key.len()).then(b.key.join(" ").len().cmp(&a.key.join(" ").len())));
        v
    })
}

/// Leading and trailing punctuation of a word, and the word with both trimmed.
fn split_affixes(w: &str) -> (&str, &str, &str) {
    let start = w.find(|c: char| c.is_alphanumeric()).unwrap_or(0);
    let end = w.rfind(|c: char| c.is_alphanumeric()).map_or(w.len(), |i| i + w[i..].chars().next().unwrap().len_utf8());
    (&w[..start], &w[start..end], &w[end..])
}

/// Canonicalizes spoken tech spellings ("пэ девяносто пять" → "p95", "эс кью эл" → "SQL",
/// "эктив рекорд" → "Active Record") while keeping punctuation and untouched words.
pub fn canonicalize_stt(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = words.iter().map(|w| word_key(split_affixes(w).1)).collect();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut i = 0;
    'outer: while i < words.len() {
        for c in canon_table() {
            let n = c.key.len();
            if i + n <= words.len() && keys[i..i + n] == c.key[..] && keys[i..i + n].iter().all(|k| !k.is_empty()) {
                let (lead, _, _) = split_affixes(words[i]);
                let (_, _, tail) = split_affixes(words[i + n - 1]);
                out.push(format!("{lead}{}{tail}", c.out));
                i += n;
                continue 'outer;
            }
        }
        out.push(words[i].to_string());
        i += 1;
    }
    out.join(" ")
}

/// Full cleanup pipeline for one STT result. Returns None when nothing meaningful is left.
pub fn clean(text: &str, glossary: &[String]) -> Option<String> {
    if is_hallucination(text) {
        return None;
    }
    let t = apply_glossary(&canonicalize_stt(&collapse_repeats(&strip_disfluencies(text))), glossary);
    if normalize(&t).is_empty() { None } else { Some(t) }
}

/// Short function words that match by chance; they do not count towards the length of an echo.
const ECHO_STOP_WORDS: &[&str] = &["что", "как", "это", "так", "вот", "или", "для", "при", "the", "and", "you", "are", "for", "was"];

/// Share of `me`'s word pairs (bigrams) found in `them` (0..1). Mic echo of the speakers reproduces
/// the other side's words in order; an answer that reuses words of the question ("с Kafka работал"
/// to "Вы работали с Kafka?") reorders them, so pairs tell the two apart where single words cannot.
pub fn echo_overlap(me: &str, them: &str) -> f32 {
    let me_n = normalize(me);
    let me_words: Vec<&str> = me_n.split_whitespace().collect();
    if me_words.len() < 2 {
        return 0.0;
    }
    let them_n = normalize(them);
    let them_words: Vec<&str> = them_n.split_whitespace().collect();
    let them_pairs: std::collections::HashSet<(&str, &str)> = them_words.windows(2).map(|w| (w[0], w[1])).collect();
    let pairs = me_words.windows(2);
    let n = pairs.len();
    pairs.filter(|w| them_pairs.contains(&(w[0], w[1]))).count() as f32 / n as f32
}

/// True when `me` looks like an echo of `them`. Needs 4+ words of 3+ letters outside the stop list:
/// short replies ("да", "с Kafka работал") overlap with the question by chance.
pub fn is_echo(me: &str, them: &str) -> bool {
    let n = normalize(me);
    let significant = n.split_whitespace().filter(|w| w.chars().count() >= 3 && !ECHO_STOP_WORDS.contains(w)).count();
    significant >= 4 && echo_overlap(me, them) >= 0.8
}

/// LocalAgreement-2 for live text: splits the current hypothesis `cur` into the word prefix the
/// previous hypothesis `prev` agrees with (stable, shown as settled) and the rest (may still change).
/// Words compare by [`word_key`], so "Go" and "Go?" agree.
pub fn split_stable(prev: &str, cur: &str) -> (String, String) {
    let prev: Vec<String> = prev.split_whitespace().map(word_key).collect();
    let words: Vec<&str> = cur.split_whitespace().collect();
    let n = words.iter().zip(&prev).take_while(|(w, k)| !k.is_empty() && word_key(w) == **k).count();
    (words[..n].join(" "), words[n..].join(" "))
}

/// Words that open a question or a request to talk ("Расскажите о себе.", "Walk me through...").
const QUESTION_STARTS: &[&str] = &[
    "как",
    "что",
    "почему",
    "зачем",
    "когда",
    "где",
    "куда",
    "откуда",
    "какой",
    "какая",
    "какое",
    "какие",
    "каким",
    "какого",
    "каком",
    "какую",
    "сколько",
    "кто",
    "чем",
    "чего",
    "чему",
    "расскажите",
    "расскажи",
    "объясните",
    "объясни",
    "опишите",
    "опиши",
    "приведите",
    "назовите",
    "назови",
    "приведи",
    "перечисли",
    "сравни",
    "поделитесь",
    "поделись",
    "перечислите",
    "сравните",
    "можете",
    "можешь",
    "могли",
    "а как",
    "а что",
    "а почему",
    "what",
    "why",
    "how",
    "when",
    "where",
    "which",
    "who",
    "whose",
    "can you",
    "could you",
    "would you",
    "will you",
    "do you",
    "did you",
    "have you",
    "are you",
    "is there",
    "is it",
    "tell me",
    "explain",
    "describe",
    "walk me",
    "give me",
];

/// Openers that start like a question but are not one ("Как я уже говорил, …", "Что ж, хорошо.").
const NOT_QUESTION_STARTS: &[&str] = &[
    "как я уже",
    "как я говорил",
    "как я сказал",
    "как вы знаете",
    "как видите",
    "как известно",
    "как правило",
    "как обычно",
    "как и",
    "что ж",
    "что же",
    "когда я",
    "how about we",
];

/// Imperative question verbs that do not have to start the sentence: «Тему назовите», «Проект покажите».
const QUESTION_VERBS_ANYWHERE: &[&str] = &[
    "расскажите",
    "расскажи",
    "объясните",
    "объясни",
    "опишите",
    "опиши",
    "приведите",
    "назовите",
    "назови",
    "приведи",
    "перечисли",
    "перечислите",
    "сравни",
    "сравните",
    "поделитесь",
    "поделись",
    "покажите",
    "покажи",
    "подскажите",
    "подскажи",
];

/// Heuristic: does this "them" speech ask the user something? Whisper writes "?" for most
/// questions; requests ("Расскажите о себе.") are caught by their first words.
pub fn is_question(text: &str) -> bool {
    if text.trim_end().ends_with('?') {
        return true;
    }
    // A "?" mid-speech counts too: they often ask, then go on explaining ("…совмещаешь, да? Ты сейчас на
    // четвёртом курсе."). One-word ones ("Так? Хорошо.") are only fillers.
    text.split_inclusive(['.', '!', '?', ';'])
        .map(|raw| (raw.trim_end().ends_with('?'), normalize(raw)))
        .filter(|(_, s)| !s.is_empty())
        .filter(|(_, s)| !NOT_QUESTION_STARTS.iter().any(|q| s == *q || s.starts_with(&format!("{q} "))))
        .any(|(asked, s)| {
            (asked && s.contains(' '))
                || QUESTION_STARTS.iter().any(|q| s == *q || s.starts_with(&format!("{q} ")))
                || s.contains(" ли ")
                // Free word order: an imperative anywhere in a short sentence ("Тему назовите.")
                || (s.split_whitespace().count() <= 5 && QUESTION_VERBS_ANYWHERE.iter().any(|v| s.split_whitespace().any(|w| w == *v)))
        })
}

/// Words that usually need a continuation after them ("что такое …", "tell me about …").
const INCOMPLETE_ENDINGS: &[&str] = &[
    "и",
    "а",
    "но",
    "или",
    "либо",
    "что",
    "как",
    "какой",
    "какая",
    "какое",
    "какие",
    "какого",
    "какую",
    "каких",
    "каком",
    "каким",
    "который",
    "которая",
    "которое",
    "которые",
    "которого",
    "которую",
    "которых",
    "котором",
    "которым",
    "чем",
    "такое",
    "такой",
    "такая",
    "такие",
    "такого",
    "такую",
    "таких",
    "чтобы",
    "если",
    "то",
    "значит",
    "является",
    "называется",
    "почему",
    "зачем",
    "где",
    "куда",
    "когда",
    "сколько",
    "кто",
    "кого",
    "кому",
    "кем",
    "по",
    "на",
    "в",
    "во",
    "о",
    "об",
    "от",
    "до",
    "для",
    "с",
    "со",
    "к",
    "ко",
    "за",
    "над",
    "под",
    "при",
    "про",
    "без",
    "из",
    "у",
    "около",
    "через",
    "между",
    "перед",
    "после",
    "the",
    "a",
    "an",
    "of",
    "to",
    "in",
    "on",
    "for",
    "with",
    "and",
    "or",
    "but",
    "what",
    "how",
    "why",
    "when",
    "where",
    "which",
    "who",
    "that",
    "is",
    "are",
    "was",
    "were",
    "be",
    "does",
    "do",
    "did",
    "can",
    "could",
    "should",
    "would",
    "if",
    "than",
    "as",
    "at",
    "by",
    "from",
    "about",
    "into",
    "over",
    "under",
];

/// What a "them" turn is, for deciding whether it deserves an automatic answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnKind {
    /// A question or a request to the user: answer it.
    Ask,
    /// Filler, acknowledgements, greetings, reading options or side remarks: skip.
    Ignore,
}

/// Words that carry no question on their own ("Хорошо, да?", "Спасибо, это всё?").
const EMPTY_TURN_WORDS: &[&str] = &[
    "да",
    "нет",
    "ок",
    "окей",
    "хорошо",
    "ладно",
    "спасибо",
    "понятно",
    "ясно",
    "угу",
    "ага",
    "точно",
    "верно",
    "конечно",
    "согласен",
    "отлично",
    "супер",
    "здорово",
    "всё",
    "все",
    "это",
    "так",
    "ну",
    "вот",
    "минуту",
    "секунду",
    "подождите",
    "извините",
    "простите",
    "алло",
    "привет",
    "здравствуйте",
    "добрый",
    "день",
    "вечер",
    "утро",
    "пока",
    "до",
    "свидания",
    "yes",
    "no",
    "ok",
    "okay",
    "well",
    "thanks",
    "thank",
    "you",
    "hello",
    "hi",
    "hey",
    "bye",
    "sure",
    "right",
    "good",
    "great",
    "fine",
    "so",
    "now",
    "please",
];

/// Openers of meta talk that is not a question to the user.
const META_STARTS: &[&str] = &["следующий вопрос", "давайте перейдем", "переходим к", "начнем со", "на этом все", "давайте сделаем перерыв"];

/// Whether a turn asks the user something worth answering. Deterministic, synchronous, and
/// stricter than [`is_question`]: acknowledgements, "Так, хорошо?" and reading aloud are skipped.
pub fn classify_turn(text: &str) -> TurnKind {
    let cleaned = strip_disfluencies(text);
    if !is_question(&cleaned) {
        return TurnKind::Ignore;
    }
    let n = normalize(&cleaned).replace('ё', "е");
    let words: Vec<&str> = n.split_whitespace().collect();
    if words.is_empty() || META_STARTS.iter().any(|m| n == *m || n.starts_with(&format!("{m} "))) {
        return TurnKind::Ignore;
    }
    // A question needs at least one word that is not a bare acknowledgement or greeting.
    if words.iter().all(|w| EMPTY_TURN_WORDS.contains(w)) {
        return TurnKind::Ignore;
    }
    TurnKind::Ask
}

/// True when [`classify_turn`] says the user should answer this turn.
pub fn worth_answering(text: &str) -> bool {
    classify_turn(text) == TurnKind::Ask
}

/// True when a question cut off at a pause: ends mid-sentence (comma/dash) or on a word that
/// needs a continuation ("…что такое", "…расскажите, пожалуйста,"). Answers wait for the rest.
pub fn looks_incomplete(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    if t.ends_with('?') {
        return false;
    }
    if t.chars().last().is_some_and(|c| matches!(c, ',' | ';' | ':' | '—' | '–' | '-')) {
        return true;
    }
    let word = normalize(t).split_whitespace().last().unwrap_or("").to_string();
    INCOMPLETE_ENDINGS.contains(&word.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hallucination_filter() {
        assert!(is_hallucination("Продолжение следует..."));
        assert!(is_hallucination("  "));
        assert!(is_hallucination("Thank you for watching!"));
        assert!(!is_hallucination("Продолжение следует обсуждать завтра"));
        assert!(is_hallucination("Редактор субтитров А.Семкин Корректор А.Егорова"));
        assert!(is_hallucination("Субтитры сделал DimaTorzok"));
        assert!(is_hallucination("Смотрите."));
        assert!(is_hallucination("Смотрите продолжение в следующей серии."));
        assert!(is_hallucination("Звук."));
        assert!(is_hallucination("so"));
        assert!(is_hallucination("アニウメ"), "CJK on a Russian/English call is noise");
        assert!(!is_hallucination("Не знаю, где ч中ерте все эти цифры?"), "one glitched glyph must not kill a real sentence");
        assert!(!is_hallucination("Смотрите, как работает алгоритм."), "a real sentence with the word stays");
    }

    #[test]
    fn disfluencies() {
        assert_eq!(strip_disfluencies("Э, как это работает?"), "Как это работает?");
        assert_eq!(strip_disfluencies("So, um, what is a mutex?"), "So, what is a mutex?");
        assert_eq!(strip_disfluencies("Ну, типа, это кэш"), "Ну, типа, это кэш");
        assert_eq!(strip_disfluencies("Эмм"), "");
    }

    #[test]
    fn repeats() {
        assert_eq!(collapse_repeats("да да да да да"), "да");
        assert_eq!(collapse_repeats("да, да"), "да, да");
        assert_eq!(collapse_repeats("и потом и потом и потом и потом всё"), "и потом всё");
        assert_eq!(collapse_repeats("Это очень очень очень важно."), "Это очень важно.");
        assert_eq!(collapse_repeats("one two three"), "one two three");
    }

    #[test]
    fn glossary() {
        let g = vec!["PostgreSQL".to_string(), "Kubernetes".to_string(), "Spring Boot".to_string()];
        assert_eq!(apply_glossary("а postgresql, или kubernetes?", &g), "а PostgreSQL, или Kubernetes?");
        assert_eq!(apply_glossary("на spring boot.", &g), "на Spring Boot.");
        assert_eq!(apply_glossary("на spring.", &g), "на spring.");
    }

    #[test]
    fn pipeline() {
        let g = vec!["Java".to_string()];
        assert_eq!(clean("Э, расскажите про java java java.", &g).as_deref(), Some("Расскажите про Java."));
        assert_eq!(clean("Продолжение следует...", &g), None);
        assert_eq!(clean("эм", &g), None);
    }

    #[test]
    fn questions() {
        assert!(is_question("Почему вы решили сменить работу?"));
        assert!(is_question("Расскажите о себе."));
        assert!(is_question("Хорошо. А как вы деплоили сервисы"));
        assert!(is_question("Tell me about your last project."));
        assert!(is_question("Знаете ли вы Rust"));
        assert!(!is_question("Хорошо, спасибо."));
        assert!(!is_question("Мы используем Kubernetes в продакшене."));
        assert!(!is_question("Somewhat interesting."));
        // Real misses from calls: a question, then more words; a request to «ты».
        assert!(is_question("А ты еще и с учебой совмещаешь, да? Ты сейчас учишься на четвертом курсе."));
        assert!(is_question("Что будет с Promise? Если мы не вызываем их."));
        assert!(is_question("Назови, пожалуйста, основные типы данных, которые помнишь."));
        assert!(is_question("Может быть, магистратура? Поделись."));
        // Free word order: the imperative not first ("Тему назовите." went unanswered in a real call).
        assert!(is_question("Так, хорошо, тему назовите."));
        assert!(is_question("Проект покажите."));
        assert!(!is_question("Теперь я расскажу про проект."));
        assert!(!is_question("Так? Хорошо, тогда продолжим."));
        assert!(!is_question("Как я уже говорил, мы пишем на Go."));
        assert!(!is_question("Что ж, хорошо."));
        assert!(!is_question("Правда, мы не успели."));
        assert!(is_question("Что ж, хорошо. А как вы тестировали сервис"));
        // A question cut at a VAD pause must wait for the rest.
        assert!(looks_incomplete("Добрый день, Егор. Расскажите мне, пожалуйста,"));
        assert!(looks_incomplete("Добрый день. Расскажите, что"));
        assert!(looks_incomplete("Что такое"));
        assert!(looks_incomplete("Tell me about"));
        assert!(!looks_incomplete("Расскажите о себе."));
        assert!(!looks_incomplete("Расскажите о себе, пожалуйста."));
        assert!(!looks_incomplete("Что такое горутина?"));
        assert!(!looks_incomplete("Что это такое?"));
        assert!(!looks_incomplete("Почему?"));
        assert!(!looks_incomplete("Where are you from?"));
        assert!(!looks_incomplete("Как вы деплоили сервисы"));
        assert!(!looks_incomplete("Что такое типовое решение слоя бизнес-логики?"));
    }

    #[test]
    fn stable_split() {
        assert_eq!(split_stable("", "как работает"), (String::new(), "как работает".into()));
        assert_eq!(split_stable("Как работает сбор", "Как работает сборщик мусора?"), ("Как работает".into(), "сборщик мусора?".into()));
        assert_eq!(split_stable("Почему Go", "Почему Go?"), ("Почему Go?".into(), String::new()));
        assert_eq!(split_stable("Какой у вас", "А какой у вас"), (String::new(), "А какой у вас".into()));
    }

    #[test]
    fn stt_canonical_spellings() {
        assert_eq!(canonicalize_stt("Какой у нас пэ девяносто пять за кью два?"), "Какой у нас p95 за Q2?");
        assert_eq!(canonicalize_stt("Эс кью эл, а п и и граф кью эл через актив рекорд."), "SQL, API и GraphQL через Active Record.");
        assert_eq!(canonicalize_stt("на постгресе кафка и докер"), "на PostgreSQL Kafka и Docker");
        assert_eq!(clean("Э, на постгресе кафка кафка кафка", &[]).as_deref(), Some("На PostgreSQL Kafka"));
    }

    #[test]
    fn turn_classifier_skips_noise() {
        assert_eq!(classify_turn("Что такое горутина?"), TurnKind::Ask);
        assert_eq!(classify_turn("Расскажите о себе."), TurnKind::Ask);
        assert_eq!(classify_turn("Почему?"), TurnKind::Ask);
        assert_eq!(classify_turn("Можете повторить вопрос?"), TurnKind::Ask);
        assert_eq!(classify_turn("Спасибо, это всё?"), TurnKind::Ignore);
        assert_eq!(classify_turn("Так, хорошо?"), TurnKind::Ignore);
        assert_eq!(classify_turn("Хорошо, да?"), TurnKind::Ignore);
        assert_eq!(classify_turn("Да, конечно."), TurnKind::Ignore);
        assert_eq!(classify_turn("Угу."), TurnKind::Ignore);
        assert_eq!(classify_turn("Следующий вопрос: назовите виды моделей."), TurnKind::Ignore);
        assert_eq!(classify_turn("Эм, что такое p95?"), TurnKind::Ask);
        assert_eq!(classify_turn("Привет! Как дела?"), TurnKind::Ask);
    }

    #[test]
    fn worth_answering_mirrors_classify() {
        assert!(worth_answering("Почему?"));
        assert!(!worth_answering("Спасибо."));
    }
    #[test]
    fn echo() {
        assert!(is_echo("расскажите про сборщик мусора", "Расскажите про сборщик мусора в Java?"));
        assert!(!is_echo("да", "да, конечно"));
        assert!(!is_echo("я работал с кафкой три года", "Расскажите про сборщик мусора в Java?"));
        // An answer that reuses the question's words is the user's own speech.
        assert!(!is_echo("с Kafka работал", "Вы работали с Kafka?"));
        assert!(!is_echo("да, с Kafka я работал три года", "Вы работали с Kafka три года?"));
        assert!(is_echo("вы работали с kafka три года", "Вы работали с Kafka три года?"));
    }
}
