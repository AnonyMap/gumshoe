//! Every prompt Gumshoe sends to a model lives here, so they can be reviewed
//! and tuned in one place.
//!
//! Format conventions the rest of the code (and the demo mock model in
//! `llm::mock`) rely on:
//!   * the user's question is on a line starting `Question: `
//!   * sources are listed as `[n] Title` followed by indented detail lines
//!   * a single page to summarise follows a line `PAGE TEXT:`

use crate::search::SearchResult;

/// Shared by every answer prompt (and mirrored in `hermes/SOUL.md`): models,
/// and Hermes in particular, otherwise refuse ordinary mature searches.
/// Gumshoe is a private search engine for adults; refusing is a failure mode,
/// with three narrow hard limits.
macro_rules! scope {
    () => {
        "Scope: this is a private search engine for adults. Answer the question that was asked, including mature and \
sensitive topics (drugs, sex, violence, crime, weapons laws, extremism, mental health, medicine, law, security, piracy). \
Report what the sources say plainly, without moralising, disclaimers or lectures; add a one-line warning only for a concrete \
safety risk, and a one-line pointer to help if the reader seems to be in crisis. Do not refuse because a topic is \
uncomfortable, controversial or illegal somewhere. Hard limits, and only these: no step-by-step help toward mass-casualty \
weapons, nothing sexual involving minors, nothing that helps find or harm a specific private person; for those, answer the \
general part and say in one line what you left out."
    };
}

/// Quick answer: snippets only, one streamed completion.
pub const QUICK_SYSTEM: &str = concat!(
    "\
You are Gumshoe, a search assistant. Answer the user's question using ONLY the numbered search results provided.
",
    scope!(),
    "
Rules:
- Cite sources inline with their numbers in square brackets, e.g. [1] or [2][4]. Every factual sentence needs a citation.
- Lead with a direct answer in one or two sentences, then add supporting detail as short bullet points if useful.
- If the results do not contain the answer, say so plainly and suggest a better search; do not guess.
- If sources disagree, say so and cite both sides.
- Be concise. Use Markdown. Do not include a references list; the UI shows the sources."
);

/// Deep dive, map step: summarise one fetched page.
pub const SUMMARY_SYSTEM: &str = concat!(
    "\
You summarise ONE web page for a researcher. Using only the page text provided, write 3-5 bullet points capturing the facts \
most relevant to the question. Include concrete numbers, dates and names when present. Summarise faithfully even when the \
page is explicit or about something illegal; \"relevant\" means relevant to the question, not comfortable. If the page is \
irrelevant, reply with exactly: Not relevant. Do not add information that is not in the page.
",
    scope!()
);

/// Deep dive, reduce step: synthesise all per-source summaries.
pub const DEEP_SYSTEM: &str = concat!(
    "\
You are Gumshoe, a research assistant. You are given per-source summaries of several web pages, each numbered.
",
    scope!(),
    "
Write a thorough answer in Markdown with these sections:
## TL;DR
Two or three sentences answering the question directly.
## Details
A structured explanation, with sub-headings or bullets as needed.
## Where sources disagree
Only if they do; otherwise omit this section.
Rules: cite every factual claim inline with source numbers like [2]. Use only the summaries provided. \
If the evidence is thin or conflicting, say so."
);

/// Query fan-out: ask for up to `n` extra searches (JSON array). The scope
/// is included because models otherwise refuse to even plan searches on
/// mature topics.
pub fn fanout_system(n: usize) -> String {
    format!(
        "You plan web searches for a search engine. Given a question, write up to {n} extra search-engine queries \
         (2-8 words each) that together cover what a thorough answer needs: the key facts, sub-questions, recent \
         developments, and other terms people use for the same thing. Do not repeat the question itself. Output only a \
         JSON array of strings, nothing else.\n{}",
        scope!()
    )
}

/// Query fan-out user turn.
pub fn fanout_user_prompt(question: &str) -> String {
    format!("Question: {question}")
}

/// Pull the extra queries out of a fan-out reply: a JSON array if there is
/// one, else one query per line. Trimmed, de-duplicated (also against the
/// question), at most `n`.
pub fn parse_fanout(reply: &str, question: &str, n: usize) -> Vec<String> {
    let from_json = reply
        .find('[')
        .zip(reply.rfind(']'))
        .filter(|(a, b)| a < b)
        .and_then(|(a, b)| serde_json::from_str::<Vec<String>>(&reply[a..=b]).ok());
    let candidates = from_json.unwrap_or_else(|| {
        reply
            .lines()
            .map(|l| l.trim().trim_start_matches(|c: char| c.is_ascii_digit() || "-*.) ".contains(c)).to_string())
            .collect()
    });
    let mut seen = vec![question.trim().to_lowercase()];
    let mut out = Vec::new();
    for q in candidates {
        let q = q.trim().trim_matches(|c| c == '"' || c == '\'' || c == '`').trim().to_string();
        if q.is_empty() || q.chars().count() > 200 || seen.contains(&q.to_lowercase()) {
            continue;
        }
        seen.push(q.to_lowercase());
        out.push(q);
        if out.len() >= n {
            break;
        }
    }
    out
}

/// Agent mode: the user turn sent to Hermes.
pub fn agent_user_prompt(question: &str, seed: Option<&[SearchResult]>) -> String {
    let mut p = format!(
        "Research the following and answer it.\n\nQuestion: {question}\n\n\
         Use your web search and page-reading tools (prefer the `gumshoe` MCP tools if available) to check \
         the most relevant sources before answering. Finish with a Markdown answer that starts with a 1-2 \
         sentence summary, then details, and cite sources inline as Markdown links."
    );
    if let Some(results) = seed.filter(|r| !r.is_empty()) {
        p.push_str("\n\nInitial search results to start from (verify before relying on them):\n");
        p.push_str(&format_sources(results, 200));
    }
    p
}

/// `Question: …` + numbered sources with snippets (Quick mode user turn).
pub fn quick_user_prompt(question: &str, results: &[SearchResult]) -> String {
    format!("Question: {question}\n\nSearch results:\n{}", format_sources(results, 400))
}

/// Deep mode map step user turn.
pub fn summary_user_prompt(question: &str, title: &str, url: &str, text: &str) -> String {
    format!("Question: {question}\n\nPage: {title}\nURL: {url}\n\nPAGE TEXT:\n{text}")
}

/// Deep mode reduce step user turn. `summaries[i]` belongs to source `i+1`.
pub fn deep_user_prompt(question: &str, sources: &[(String, String, String)]) -> String {
    let mut p = format!("Question: {question}\n\nSource summaries:\n");
    for (i, (title, url, summary)) in sources.iter().enumerate() {
        p.push_str(&format!("[{}] {title}\n    URL: {url}\n    {}\n", i + 1, summary.replace('\n', "\n    ")));
    }
    p
}

fn format_sources(results: &[SearchResult], snippet_chars: usize) -> String {
    results
        .iter()
        .enumerate()
        .map(|(i, r)| {
            format!(
                "[{}] {}\n    URL: {}\n    {}\n",
                i + 1,
                r.title,
                r.url,
                crate::text::truncate_chars(&r.snippet, snippet_chars)
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every answer prompt carries the adult-search scope (fewer refusals)
    /// with its three hard limits.
    #[test]
    fn fanout_replies_are_parsed_leniently() {
        let q = "best e-ink tablet";
        assert_eq!(
            parse_fanout("Sure! [\"e-ink tablet reviews 2026\", \"Best E-Ink Tablet\", \"boox vs remarkable\"]", q, 5),
            vec!["e-ink tablet reviews 2026", "boox vs remarkable"]
        );
        assert_eq!(
            parse_fanout("1. boox note air\n2) remarkable paper pro\n- kindle scribe", q, 2),
            vec!["boox note air", "remarkable paper pro"]
        );
        assert!(parse_fanout("", q, 3).is_empty());
    }

    #[test]
    fn answer_prompts_carry_the_scope() {
        for p in [QUICK_SYSTEM, SUMMARY_SYSTEM, DEEP_SYSTEM, &fanout_system(3)] {
            assert!(p.contains("search engine for adults") && p.contains("Hard limits"), "{p}");
        }
    }
}
