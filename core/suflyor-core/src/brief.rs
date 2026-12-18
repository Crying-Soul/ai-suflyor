//! «Досье»: a short brief of a large context for the quick tier.
//! The full tier reads the whole context from its cached system prompt; the quick tier must answer
//! within a second, so it gets this brief instead. It is written once by the full model and kept in
//! `brief.md` next to the call, keyed by a hash of the context: the user may edit it, and the edit
//! stays until the materials change.

use std::path::Path;

pub const FILE: &str = "brief.md";

/// A smaller context goes to the quick tier as is: a brief would save little.
pub const MIN_TOKENS: u64 = 8_000;

pub const SYSTEM: &str = "You prepare a brief for an assistant that helps the user live during a call, interview, exam or online test. \
The materials follow: <about_user> and documents about the user, the company, the task, earlier calls and this call. \
Follow the role and task stated in the materials. Condense them into at most 4000 tokens of markdown, in the user's language ({user_language}), technical terms in English. Sections: \
the key facts, definitions and steps from the materials; the user's stack and level when relevant; each project as a short STAR story with the real numbers; strengths and weak spots; \
the role, the company, the task and the people; \
weak points or gaps against the requirements in the materials, and how to present them honestly \
(the closest real experience, or how they would learn it); \
likely questions with the best answer the materials support, each answer two or three sentences the user can say aloud. \
Make the likely questions the last section and put the line <!-- prepared --> right before its heading. \
Keep exact numbers, thresholds, dates, names and versions, and requirement and artifact ids verbatim \
(PAY-xx, BKG-xx, SYS-xx, REL-xx, IDEF0 arrows like M5, I1, O2): a lost id or number loses the answer. \
If the materials define a notation or identifier dictionary (what C1, I1, M1, O2, Ц1 mean in this project's diagrams), keep that mapping verbatim. \
Never add facts that are not in the materials. \
If the materials describe an exam (<this_call mode=\"exam\"> or exam notes), skip STAR stories, salary and company fit: \
build the key definitions, facts, formulas and classifications of the subject, then likely exam questions with short correct answers. No preamble.";

/// Marks the likely-questions section, the last one of a brief.
const PREPARED: &str = "<!-- prepared -->";

/// The likely questions with their answers: the full tier reads them so both tiers say the same.
pub fn prepared(brief: &str) -> Option<&str> {
    let (_, rest) = brief.split_once(PREPARED)?;
    Some(rest.trim()).filter(|r| !r.is_empty())
}

/// The context with the prepared answers of `brief` after it.
pub fn with_prepared(context: &str, brief: Option<&str>) -> String {
    match brief.and_then(prepared) {
        Some(p) => format!("{context}<prepared_answers>\n{p}\n</prepared_answers>\n\n"),
        None => context.to_string(),
    }
}

/// FNV-1a of the context: stable across builds (std's hasher is not), enough to spot a change.
#[cfg(test)]
pub fn key(context: &str) -> String {
    let h = context.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016x}")
}

/// Bumped when SYSTEM changes enough that stored briefs must rebuild: the old header stops matching.
const VERSION: u32 = 3;

fn header(key: &str) -> String {
    format!("<!-- source: {key} v{VERSION} -->")
}

/// The stored brief, if it was made from this very context.
pub fn cached(dir: &Path, key: &str) -> Option<String> {
    let s = std::fs::read_to_string(dir.join(FILE)).ok()?;
    let (first, body) = s.split_once('\n')?;
    (first.trim() == header(key) && !body.trim().is_empty()).then(|| body.trim().to_string())
}

pub fn store(dir: &Path, key: &str, body: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(FILE), format!("{}\n{}\n", header(key), body.trim()))
}

/// True when the brief stands in for the files in the system prompt (and the corpus is searched):
/// the quick tier is on and the whole context is over `MIN_TOKENS`.
pub fn stands_in(a: &crate::context::Assembled, quick: bool) -> bool {
    quick && a.tokens() >= MIN_TOKENS
}

/// The RAG index is needed when a brief stands in for the files or when the context budget
/// skipped documents that must still be searchable (also with the quick tier off).
pub fn searchable(a: &crate::context::Assembled, quick: bool) -> bool {
    stands_in(a, quick) || a.skipped > 0
}

/// The system context of each tier for `a` with a current `brief`, as `call::apply` hands them
/// over. Small context: both tiers read everything (a brief only lends its prepared answers).
/// Large: both read the notes plus the brief standing in for the files; until the brief is built
/// in the background, both read the whole context.
pub fn systems(a: &crate::context::Assembled, brief: Option<&str>, quick: bool) -> (String, String) {
    if !stands_in(a, quick) {
        let full = with_prepared(&a.text, brief);
        return (full.clone(), full);
    }
    match brief {
        Some(b) => tiers(&a.body, Some(b)),
        None => (a.text.clone(), a.text.clone()),
    }
}

/// A large context for both tiers: the notes stay verbatim, the brief stands in for the files.
/// The full tier gets the brief without its prepared section plus `<prepared_answers>` after it,
/// so the answers are not repeated; the quick tier reads the brief whole.
pub fn tiers(body: &str, brief: Option<&str>) -> (String, String) {
    let Some(b) = brief.map(str::trim).filter(|b| !b.is_empty()) else {
        return (body.to_string(), body.to_string());
    };
    let quick = format!("{}\n<brief>\n{b}\n</brief>\n", body.trim_end());
    let full = match prepared(b) {
        Some(p) => {
            let head = b.split_once(PREPARED).map_or("", |(h, _)| h.trim_end());
            format!("{}\n<brief>\n{head}\n</brief>\n<prepared_answers>\n{p}\n</prepared_answers>\n\n", body.trim_end())
        }
        None => quick.clone(),
    };
    (full, quick)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_while_the_context_is_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let k = key("context v1");
        assert!(cached(dir.path(), &k).is_none());
        store(dir.path(), &k, "## Стек\nGo, Kubernetes").unwrap();
        assert_eq!(cached(dir.path(), &k).as_deref(), Some("## Стек\nGo, Kubernetes"));
        // A hand edit keeps the header: still valid.
        let edited = std::fs::read_to_string(dir.path().join(FILE)).unwrap().replace("Go,", "Go 1.23,");
        std::fs::write(dir.path().join(FILE), edited).unwrap();
        assert_eq!(cached(dir.path(), &k).as_deref(), Some("## Стек\nGo 1.23, Kubernetes"));
        // New materials: rebuilt.
        assert!(cached(dir.path(), &key("context v2")).is_none());
        assert_ne!(key("a"), key("b"));
    }

    #[test]
    fn prepared_answers_go_after_the_context() {
        let b = "## Стек\nGo\n\n<!-- prepared -->\n## Вероятные вопросы\n- Почему Go? — Простота.";
        assert_eq!(prepared(b), Some("## Вероятные вопросы\n- Почему Go? — Простота."));
        assert_eq!(prepared("## Стек\nGo"), None);
        assert_eq!(prepared("x <!-- prepared -->  "), None);
        let c = with_prepared("<about_user>\nGo\n</about_user>\n\n", Some(b));
        assert!(c.starts_with("<about_user>") && c.ends_with("Простота.\n</prepared_answers>\n\n"), "{c}");
        assert_eq!(with_prepared("ctx", None), "ctx");
    }

    #[test]
    fn small_context_gets_everything_large_gets_the_brief() {
        let small =
            crate::context::Assembled { text: "заметки".into(), body: "<about_user>\nзаметки\n</about_user>\n\n".into(), ..Default::default() };
        assert_eq!(systems(&small, None, true), (small.text.clone(), small.text.clone()));
        assert!(!stands_in(&small, true));
        // Large: the notes stay, the brief stands in for the files; the full tier also gets prepared.
        let large = crate::context::Assembled {
            text: format!("{}файл", "x".repeat(24_000)), // ≥ MIN_TOKENS
            body: "<about_user>\nзаметки\n</about_user>\n\n".into(),
            ..Default::default()
        };
        let brief = "## Стек\nGo\n\n<!-- prepared -->\n## Вероятные вопросы\n- Почему Go? — Простота.";
        let (full, quick) = systems(&large, Some(brief), true);
        assert!(full.starts_with("<about_user>") && full.contains("<brief>") && full.contains("<prepared_answers>"), "{full}");
        assert_eq!(full.matches("Почему Go?").count(), 1, "prepared answers are not repeated: {full}");
        assert_eq!(quick.matches("Почему Go?").count(), 1, "quick reads the whole brief: {quick}");
        assert!(!full.contains(&"x".repeat(50)), "the files stand in: {full}");
        assert!(quick.contains("<brief>") && !quick.contains("<prepared_answers>"), "{quick}");
        assert!(stands_in(&large, true));
        assert!(!stands_in(&large, false), "no quick tier: no brief path");
        assert!(searchable(&large, true));
        assert!(!searchable(&large, false), "a large context with all files in the prompt needs no index");
        let skipped = crate::context::Assembled { skipped: 1, ..Default::default() };
        assert!(searchable(&skipped, false), "skipped documents stay searchable without the quick tier");
    }
}
