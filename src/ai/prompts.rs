//! Every prompt Gumshoe sends to a model lives here, so they can be reviewed
//! and tuned in one place.
//!
//! Format conventions the rest of the code (and the demo mock model in
//! `llm::mock`) rely on:
//!   * the user's question is on a line starting `Question: `
//!   * sources are listed as `[n] Title` followed by indented detail lines
//!   * a single page to summarise follows a line `PAGE TEXT:`

use crate::search::SearchResult;

/// Quick answer: snippets only, one streamed completion.
pub const QUICK_SYSTEM: &str = "\
You are Gumshoe, a search assistant. Answer the user's question using ONLY the numbered search results provided.
Rules:
- Cite sources inline with their numbers in square brackets, e.g. [1] or [2][4]. Every factual sentence needs a citation.
- Lead with a direct answer in one or two sentences, then add supporting detail as short bullet points if useful.
- If the results do not contain the answer, say so plainly and suggest a better search; do not guess.
- If sources disagree, say so and cite both sides.
- Be concise. Use Markdown. Do not include a references list; the UI shows the sources.";

/// Deep dive, map step: summarise one fetched page.
pub const SUMMARY_SYSTEM: &str = "\
You summarise ONE web page for a researcher. Using only the page text provided, write 3-5 bullet points capturing the facts \
most relevant to the question. Include concrete numbers, dates and names when present. If the page is irrelevant, \
reply with exactly: Not relevant. Do not add information that is not in the page.";

/// Deep dive, reduce step: synthesise all per-source summaries.
pub const DEEP_SYSTEM: &str = "\
You are Gumshoe, a research assistant. You are given per-source summaries of several web pages, each numbered.
Write a thorough answer in Markdown with these sections:
## TL;DR
Two or three sentences answering the question directly.
## Details
A structured explanation, with sub-headings or bullets as needed.
## Where sources disagree
Only if they do; otherwise omit this section.
Rules: cite every factual claim inline with source numbers like [2]. Use only the summaries provided. \
If the evidence is thin or conflicting, say so.";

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
