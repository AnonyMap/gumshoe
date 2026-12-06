//! Built-in fake model for demo mode and tests.
//!
//! It reads the prompt formats defined in `ai::prompts` (question line,
//! numbered sources, `PAGE TEXT:`) and writes plausible, clearly-labelled demo
//! answers with citations, streamed word by word, so the whole UI — sources,
//! citations, deep-dive summaries, agent steps — can be shown without a GPU.

use std::time::Duration;

use futures::Stream;

use super::{ChatMessage, LlmEvent};

/// What kind of answer the caller wants (the mock cannot infer it reliably).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockTask {
    Quick,
    Summary,
    Deep,
    Agent,
    /// Query fan-out: a JSON array of extra searches.
    FanOut,
}

const FOOTER: &str =
    "\n\n_Demo output from Gumshoe's built-in mock model. Add a real provider in Settings to get real answers._";

/// Produce the full answer text for `messages`.
pub fn respond(task: MockTask, messages: &[ChatMessage]) -> String {
    let user = messages.iter().rev().find(|m| m.role == "user").map(|m| m.content.as_str()).unwrap_or("");
    let question =
        user.lines().find_map(|l| l.strip_prefix("Question: ")).unwrap_or("your question").trim().to_string();
    let sources: Vec<(usize, String)> = user
        .lines()
        .filter_map(|l| {
            let rest = l.strip_prefix('[')?;
            let (n, title) = rest.split_once("] ")?;
            Some((n.parse().ok()?, title.trim().to_string()))
        })
        .collect();
    let cite = |i: usize| sources.get(i).map(|(n, _)| format!("[{n}]")).unwrap_or_default();
    let title = |i: usize| sources.get(i).map(|(_, t)| t.clone()).unwrap_or_else(|| "one source".into());

    match task {
        MockTask::FanOut => serde_json::json!([
            format!("{question} explained"),
            format!("{question} pros and cons"),
            format!("latest {question}")
        ])
        .to_string(),
        MockTask::Summary => {
            // Skip the page's first line (its heading) and take a few sentences.
            let text = user.split("PAGE TEXT:").nth(1).unwrap_or("").trim();
            let body: String = text.lines().skip(1).collect::<Vec<_>>().join(" ");
            let body = if body.is_empty() { text.to_string() } else { body };
            let sentences: Vec<&str> =
                body.split_inclusive('.').map(str::trim).filter(|s| s.len() > 20).take(3).collect();
            if sentences.is_empty() {
                return "Not relevant.".into();
            }
            sentences.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n")
        }
        MockTask::Quick => format!(
            "**{question}** comes down to configuration and use case more than anything else {c0}{c2}.\n\n\
             - *{t0}* walks through the practical steps {c0}.\n\
             - Measured results vary with setup rather than hardware {c2}.\n\
             - Community opinion is mostly positive, with some preferring simpler tools {c3}.{FOOTER}",
            c0 = cite(0),
            c2 = cite(2),
            c3 = cite(3),
            t0 = title(0)
        ),
        MockTask::Deep => format!(
            "## TL;DR\nFor **{question}**, the sources agree you should start small, measure, and only then add complexity {c0}{c1}.\n\n\
             ## Details\n\
             - **Getting started:** {t0} recommends a step-by-step approach {c0}.\n\
             - **Expectations:** reliability matters most to practitioners; newcomers care about setup speed {c1}{c2}.\n\
             - **Pitfalls:** most problems come from configuration mistakes rather than the tool itself {c2}.\n\n\
             ## Where sources disagree\nOne source is more cautious about the trade-offs than the others {c1}.{FOOTER}",
            c0 = cite(0),
            c1 = cite(1),
            c2 = cite(2),
            t0 = title(0)
        ),
        MockTask::Agent => format!(
            "**Summary:** after searching and reading the top pages, the evidence on **{question}** points to a \
             measured, incremental approach.\n\n\
             The [practical guide](https://fieldnotes.gumshoe-demo.example/) and the \
             [FAQ](https://answers.gumshoe-demo.example/) agree on the basics; the benchmark write-up adds that \
             configuration matters more than hardware.{FOOTER}"
        ),
    }
}

/// Stream `text` word by word with a small delay, like a real model.
pub fn stream_text(text: String) -> impl Stream<Item = anyhow::Result<LlmEvent>> + Send + 'static {
    async_stream::stream! {
        let mut first = true;
        for word in text.split_inclusive(' ') {
            if !first {
                tokio::time::sleep(Duration::from_millis(12)).await;
            }
            first = false;
            yield Ok(LlmEvent::Delta(word.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_answer_cites_given_sources() {
        let msgs =
            vec![ChatMessage::user("Question: rust\n\nSearch results:\n[1] A\n    URL: u\n[2] B\n[3] C\n[4] D\n")];
        let out = respond(MockTask::Quick, &msgs);
        assert!(out.contains("[1]") && out.contains("[3]") && out.contains("rust"));
    }

    #[test]
    fn summary_uses_page_text() {
        let msgs =
            vec![ChatMessage::user("Question: q\n\nPAGE TEXT:\nThis page says something quite specific. Short.")];
        assert_eq!(respond(MockTask::Summary, &msgs), "- This page says something quite specific.");
    }
}
