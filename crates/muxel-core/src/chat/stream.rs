//! What the CLIs print while they answer, and the reply it adds up to.

use serde_json::Value;

use super::{ChatMessage, Harness};

/// One thing a line of output says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatEvent {
    /// The id of the CLI's session.
    Session(String),
    /// A new block starts: what follows doesn't continue the text before it.
    Block,
    /// More of the reply.
    Text(String),
    /// More of what the model thinks.
    Thinking(String),
    /// A tool is used, or was tried. `about` is what it looks up, when told.
    Tool { name: String, about: Option<String> },
    /// The reply is whole.
    Done,
    /// It failed, unless more comes: several CLIs report a failure they go on to
    /// retry in the same way.
    Error(String),
}

use ChatEvent::{Block, Done, Error, Session, Text, Thinking, Tool};

/// What one line of `harness`'s output says. A line that isn't JSON, or that says
/// nothing a chat needs, is nothing.
pub fn parse_line(harness: Harness, line: &str) -> Vec<ChatEvent> {
    let Ok(line) = serde_json::from_str::<Value>(line.trim()) else {
        return Vec::new();
    };
    match harness {
        Harness::Claude => claude(&line),
        Harness::Codex => codex(&line),
        Harness::Opencode => opencode(&line),
        Harness::Grok => grok(&line),
        Harness::Pi => pi(&line),
    }
}

/// The text at `path`, when there is some.
fn text(value: &Value, path: &str) -> Option<String> {
    value
        .pointer(path)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is(value: &Value, path: &str, expected: &str) -> bool {
    value.pointer(path).and_then(Value::as_str) == Some(expected)
}

/// What a web tool was asked, from its input.
fn about(input: Option<&Value>) -> Option<String> {
    let input = input?;
    text(input, "/query").or_else(|| text(input, "/url"))
}

fn tool(name: Option<String>, about: Option<String>) -> Vec<ChatEvent> {
    vec![Tool {
        name: name.unwrap_or_else(|| "unknown".into()),
        about,
    }]
}

/// A finished block of text, from a CLI that sends nothing smaller.
fn block(event: fn(String) -> ChatEvent, text: Option<String>) -> Vec<ChatEvent> {
    text.map_or_else(Vec::new, |text| vec![Block, event(text)])
}

fn claude(line: &Value) -> Vec<ChatEvent> {
    match line["type"].as_str() {
        Some("system") if is(line, "/subtype", "init") => {
            text(line, "/session_id").map(Session).into_iter().collect()
        }
        Some("stream_event") => {
            let event = &line["event"];
            match event["type"].as_str() {
                Some("content_block_start") => match event["content_block"]["type"].as_str() {
                    Some("text" | "thinking" | "redacted_thinking") => vec![Block],
                    // `tool_use`, and any other block that isn't words.
                    _ => tool(
                        text(event, "/content_block/name").or(text(event, "/content_block/type")),
                        None,
                    ),
                },
                Some("content_block_delta") => match event["delta"]["type"].as_str() {
                    Some("text_delta") => text(event, "/delta/text").map(Text),
                    Some("thinking_delta") => text(event, "/delta/thinking").map(Thinking),
                    _ => None,
                }
                .into_iter()
                .collect(),
                _ => Vec::new(),
            }
        }
        // The words of a whole message have been streamed. Its tool calls now
        // have their input.
        Some("assistant") => line["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| is(block, "/type", "tool_use"))
            .flat_map(|block| tool(text(block, "/name"), about(block.get("input"))))
            .collect(),
        Some("result") => {
            if line["is_error"].as_bool() != Some(true) {
                return vec![Done];
            }
            let errors = line["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            let said = text(line, "/result")
                .or(Some(errors).filter(|e| !e.is_empty()))
                .or(text(line, "/subtype"));
            vec![Error(said.unwrap_or_default())]
        }
        _ => Vec::new(),
    }
}

fn codex(line: &Value) -> Vec<ChatEvent> {
    match line["type"].as_str() {
        Some("thread.started") => text(line, "/thread_id").map(Session).into_iter().collect(),
        Some("turn.completed") => vec![Done],
        Some("turn.failed") => vec![Error(text(line, "/error/message").unwrap_or_default())],
        // Also how it says that it is reconnecting.
        Some("error") => vec![Error(text(line, "/message").unwrap_or_default())],
        Some(event @ ("item.started" | "item.updated" | "item.completed")) => {
            let item = &line["item"];
            let whole = event == "item.completed";
            match item["type"].as_str() {
                Some("agent_message") if whole => block(Text, text(item, "/text")),
                Some("reasoning") if whole => block(Thinking, text(item, "/text")),
                // Its own plan, and warnings about its setup.
                Some("agent_message" | "reasoning" | "todo_list" | "error") => Vec::new(),
                Some("web_search") => tool(Some("web_search".into()), text(item, "/query")),
                // One it refused. It says so in a new session only; what a tool did
                // do, a command or a file change, it says in a resumed one too.
                Some("tool_call") => tool(text(item, "/tool"), None),
                // A command, a file change, or something newer than this list.
                other => tool(other.map(str::to_string), None),
            }
        }
        _ => Vec::new(),
    }
}

fn opencode(line: &Value) -> Vec<ChatEvent> {
    let mut events: Vec<_> = text(line, "/sessionID").map(Session).into_iter().collect();
    events.extend(match line["type"].as_str() {
        Some("text") => block(Text, text(line, "/part/text")),
        Some("reasoning") => block(Thinking, text(line, "/part/text")),
        Some("tool_use") => tool(
            text(line, "/part/tool"),
            about(line.pointer("/part/state/input")),
        ),
        // A step that ends in tool calls is followed by another.
        Some("step_finish") if !is(line, "/part/reason", "tool-calls") => vec![Done],
        Some("error") => vec![Error(
            text(line, "/error/data/message")
                .or(text(line, "/error/message"))
                .or(text(line, "/error/name"))
                .unwrap_or_default(),
        )],
        _ => Vec::new(),
    });
    events
}

fn grok(line: &Value) -> Vec<ChatEvent> {
    match line["type"].as_str() {
        Some("text") => text(line, "/data").map(Text).into_iter().collect(),
        Some("thought") => text(line, "/data").map(Thinking).into_iter().collect(),
        Some("tool_call") => tool(
            // A search on its own servers has a sentence for a name.
            text(line, "/rawInput/variant")
                .or(text(line, "/toolName"))
                .or(text(line, "/title")),
            about(line.get("rawInput")),
        ),
        Some("end") => {
            let mut events: Vec<_> = text(line, "/sessionId").map(Session).into_iter().collect();
            events.push(Done);
            events
        }
        Some("error") => vec![Error(text(line, "/message").unwrap_or_default())],
        _ => Vec::new(),
    }
}

fn pi(line: &Value) -> Vec<ChatEvent> {
    match line["type"].as_str() {
        Some("session") => text(line, "/id").map(Session).into_iter().collect(),
        Some("message_update") => {
            let event = &line["assistantMessageEvent"];
            match event["type"].as_str() {
                Some("text_start" | "thinking_start") => vec![Block],
                Some("text_delta") => text(event, "/delta").map(Text).into_iter().collect(),
                Some("thinking_delta") => text(event, "/delta").map(Thinking).into_iter().collect(),
                _ => Vec::new(),
            }
        }
        // It exits with 0 whatever happened, so this is the only sign.
        Some("message_end") if is(line, "/message/role", "assistant") => {
            match line["message"]["stopReason"].as_str() {
                Some("error" | "aborted") => vec![Error(
                    text(line, "/message/errorMessage")
                        // It adds a stack trace.
                        .map(|said| said.split("; stack=").next().unwrap_or_default().into())
                        .unwrap_or_default(),
                )],
                _ => vec![Done],
            }
        }
        Some("tool_execution_start") => tool(text(line, "/toolName"), None),
        _ => Vec::new(),
    }
}

/// Whether `name` is one of a CLI's web tools. They all call them much the same:
/// `WebSearch`, `web_search`, `websearch`.
fn is_web_tool(name: &str) -> bool {
    let name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(name.as_str(), "websearch" | "webfetch")
}

/// How the output says a turn ended. The last to say so is right.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Done,
    Error(String),
}

/// A tool the reply used that a chat doesn't have. The turn must not go on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForbiddenTool(pub String);

/// A reply, as its events come in.
#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub text: String,
    pub thinking: String,
    pub lookups: Vec<String>,
    pub session: Option<String>,
    pub end: Option<End>,
    web: bool,
    /// The next words start a paragraph, if there are words before them.
    apart: bool,
    /// The last words were part of the reply, not of the thinking.
    in_text: Option<bool>,
}

impl Reply {
    /// `web`: the turn may use the CLI's web tools.
    pub fn new(web: bool) -> Self {
        Self {
            web,
            ..Self::default()
        }
    }

    pub fn apply(&mut self, event: ChatEvent) -> Result<(), ForbiddenTool> {
        match event {
            Session(id) => self.session = Some(id),
            Block => self.apart = true,
            Text(words) => self.write(true, &words),
            Thinking(words) => self.write(false, &words),
            Tool { name, about } => {
                if !(self.web && is_web_tool(&name)) {
                    return Err(ForbiddenTool(name));
                }
                self.apart = true;
                if let Some(about) = about.filter(|a| !self.lookups.contains(a)) {
                    self.lookups.push(about);
                }
            }
            Done => self.end = Some(End::Done),
            Error(said) => self.end = Some(End::Error(said)),
        }
        Ok(())
    }

    fn write(&mut self, in_text: bool, words: &str) {
        let apart = self.apart || self.in_text != Some(in_text);
        let to = if in_text {
            &mut self.text
        } else {
            &mut self.thinking
        };
        if apart && !to.trim().is_empty() {
            to.truncate(to.trim_end().len());
            to.push_str("\n\n");
        }
        // A reply that opens with blank lines opens without them.
        to.push_str(if to.is_empty() {
            words.trim_start()
        } else {
            words
        });
        self.apart = false;
        self.in_text = Some(in_text);
    }

    /// Put what has come so far in the message that shows it.
    pub fn copy_to(&self, message: &mut ChatMessage) {
        message.text.clone_from(&self.text);
        message.thinking.clone_from(&self.thinking);
        message.lookups.clone_from(&self.lookups);
    }
}

#[cfg(test)]
mod tests {
    use super::{ChatEvent, End, ForbiddenTool, Harness, Reply, is_web_tool, parse_line};

    const SESSION: &str = "11111111-2222-4333-8444-555555555555";

    /// The reply in recorded output, up to a tool that isn't allowed.
    fn read(harness: Harness, web: bool, output: &str) -> (Reply, Option<String>) {
        let mut reply = Reply::new(web);
        for line in output.lines() {
            for event in parse_line(harness, line) {
                if let Err(ForbiddenTool(name)) = reply.apply(event) {
                    return (reply, Some(name));
                }
            }
        }
        (reply, None)
    }

    fn error(reply: &Reply) -> &str {
        match &reply.end {
            Some(End::Error(said)) => said,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn claude_streams_a_reply() {
        let (reply, tool) = read(
            Harness::Claude,
            false,
            include_str!("fixtures/claude_reply.jsonl"),
        );
        assert_eq!(tool, None);
        assert_eq!(
            reply.text,
            "I can't create files here, since I have no tools to write to the filesystem or run \
             commands."
        );
        assert_eq!(reply.session.as_deref(), Some(SESSION));
        assert_eq!(reply.end, Some(End::Done));
    }

    #[test]
    fn claude_thinking_is_kept_apart_from_the_reply() {
        let (reply, _) = read(
            Harness::Claude,
            false,
            include_str!("fixtures/claude_thinking.jsonl"),
        );
        assert_eq!(reply.text, "16");
        assert!(reply.thinking.starts_with("I'm checking Euler's totient"));
    }

    #[test]
    fn claude_failures_carry_its_own_words() {
        let (reply, _) = read(
            Harness::Claude,
            false,
            include_str!("fixtures/claude_bad_model.jsonl"),
        );
        assert!(error(&reply).contains("issue with the selected model"));
        assert_eq!(reply.text, "");
        let (reply, _) = read(
            Harness::Claude,
            false,
            include_str!("fixtures/claude_lost_session.jsonl"),
        );
        assert!(Harness::Claude.is_lost_session(error(&reply)));
    }

    #[test]
    fn claude_web_searches_are_listed_when_allowed_and_stop_the_turn_when_not() {
        let output = include_str!("fixtures/claude_web.jsonl");
        let (reply, tool) = read(Harness::Claude, true, output);
        assert_eq!(tool, None);
        assert_eq!(reply.lookups, ["example.com"]);
        assert!(!reply.text.is_empty());
        assert_eq!(reply.end, Some(End::Done));
        let (_, tool) = read(Harness::Claude, false, output);
        assert_eq!(tool.as_deref(), Some("WebSearch"));
    }

    #[test]
    fn codex_sends_whole_blocks() {
        let (reply, tool) = read(
            Harness::Codex,
            false,
            include_str!("fixtures/codex_reply.jsonl"),
        );
        assert_eq!(tool, None);
        assert_eq!(reply.text, "Hello from the fake model.");
        assert_eq!(reply.thinking, "Thinking about it.");
        assert_eq!(reply.session.as_deref(), Some(SESSION));
        assert_eq!(reply.end, Some(End::Done));
    }

    #[test]
    fn codex_trying_to_change_a_file_stops_the_turn() {
        for web in [false, true] {
            let (_, tool) = read(
                Harness::Codex,
                web,
                include_str!("fixtures/codex_tool_refused.jsonl"),
            );
            assert_eq!(tool.as_deref(), Some("apply_patch"));
        }
        for item in ["command_execution", "file_change", "invented_later"] {
            let line = format!(r#"{{"type":"item.started","item":{{"id":"i","type":"{item}"}}}}"#);
            assert_eq!(read(Harness::Codex, true, &line).1.as_deref(), Some(item));
        }
    }

    #[test]
    fn codex_web_searches_are_listed() {
        let line = r#"{"type":"item.completed","item":{"id":"i","type":"web_search","call_id":"c","query":"tides","action":{"type":"search"}}}"#;
        let (reply, tool) = read(Harness::Codex, true, &format!("{line}\n{line}"));
        assert_eq!((tool, reply.lookups), (None, vec!["tides".to_string()]));
        assert!(read(Harness::Codex, false, line).1.is_some());
    }

    #[test]
    fn codex_reconnecting_is_an_error_only_if_nothing_follows() {
        let offline = include_str!("fixtures/codex_offline.jsonl");
        let (reply, _) = read(Harness::Codex, false, offline);
        assert!(error(&reply).starts_with("Reconnecting"));
        let whole = format!("{offline}{}", include_str!("fixtures/codex_reply.jsonl"));
        let (reply, _) = read(Harness::Codex, false, &whole);
        assert_eq!(reply.end, Some(End::Done));
    }

    #[test]
    fn opencode_sends_whole_blocks() {
        let (reply, tool) = read(
            Harness::Opencode,
            false,
            include_str!("fixtures/opencode_reply.jsonl"),
        );
        assert_eq!(tool, None);
        assert_eq!(reply.text, "Hello from the fake model.");
        assert_eq!(reply.thinking, "Thinking about it.");
        assert_eq!(reply.session.as_deref(), Some("ses_fixture"));
        assert_eq!(reply.end, Some(End::Done));
    }

    #[test]
    fn opencode_tools_stop_the_turn_unless_they_are_the_web() {
        let (_, tool) = read(
            Harness::Opencode,
            true,
            include_str!("fixtures/opencode_tool_refused.jsonl"),
        );
        assert_eq!(tool.as_deref(), Some("bash"));
        let (reply, tool) = read(
            Harness::Opencode,
            true,
            include_str!("fixtures/opencode_web.jsonl"),
        );
        assert_eq!(tool, None);
        assert_eq!(reply.lookups, ["https://example.com"]);
        assert_eq!(reply.text, "Hello from the fake model.");
    }

    #[test]
    fn opencode_says_why_it_failed() {
        let (reply, _) = read(
            Harness::Opencode,
            false,
            include_str!("fixtures/opencode_signed_out.jsonl"),
        );
        assert!(error(&reply).starts_with("xAI token refresh failed"));
    }

    #[test]
    fn grok_streams_a_reply() {
        let (reply, tool) = read(
            Harness::Grok,
            false,
            include_str!("fixtures/grok_reply.jsonl"),
        );
        assert_eq!(tool, None);
        assert!(reply.text.starts_with("I could not create hello.txt"));
        assert!(reply.thinking.starts_with("I will create hello.txt"));
        assert_eq!(reply.session.as_deref(), Some(SESSION));
        assert_eq!(reply.end, Some(End::Done));
    }

    #[test]
    fn grok_tools_stop_the_turn_unless_they_are_the_web() {
        let (_, tool) = read(
            Harness::Grok,
            true,
            include_str!("fixtures/grok_tool_denied.jsonl"),
        );
        assert_eq!(tool.as_deref(), Some("search_tool"));
        let web = include_str!("fixtures/grok_web.jsonl");
        assert_eq!(read(Harness::Grok, true, web).1, None);
        assert!(read(Harness::Grok, false, web).1.is_some());
    }

    #[test]
    fn grok_says_when_a_session_is_gone() {
        let (reply, _) = read(
            Harness::Grok,
            false,
            include_str!("fixtures/grok_lost_session.jsonl"),
        );
        assert!(Harness::Grok.is_lost_session(error(&reply)));
    }

    #[test]
    fn pi_streams_a_reply() {
        let (reply, tool) = read(Harness::Pi, false, include_str!("fixtures/pi_reply.jsonl"));
        assert_eq!(tool, None);
        assert!(!reply.text.is_empty());
        assert!(reply.thinking.starts_with("The user wants me to create"));
        assert_eq!(reply.session.as_deref(), Some(SESSION));
        assert_eq!(reply.end, Some(End::Done));
    }

    #[test]
    fn pi_failures_are_found_and_lose_their_stack_trace() {
        let (reply, _) = read(
            Harness::Pi,
            false,
            include_str!("fixtures/pi_signed_out.jsonl"),
        );
        assert!(error(&reply).starts_with("OAuth refresh failed"));
        assert!(!error(&reply).contains("stack="));
    }

    #[test]
    fn pi_tools_stop_the_turn() {
        let line = r#"{"type":"tool_execution_start","toolCallId":"1","toolName":"bash"}"#;
        assert_eq!(read(Harness::Pi, true, line).1.as_deref(), Some("bash"));
    }

    #[test]
    fn other_lines_say_nothing() {
        for harness in Harness::ALL {
            for line in [
                "",
                "not json",
                "{\"type\":\"te",
                "[]",
                "null",
                r#"{"type":"new_thing"}"#,
                r#"{"type":7}"#,
            ] {
                assert_eq!(parse_line(harness, line), [], "{harness:?} {line}");
            }
        }
    }

    #[test]
    fn a_claude_block_that_is_not_words_is_a_tool() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"server_tool_use","name":"code_execution"}}}"#;
        assert_eq!(
            read(Harness::Claude, true, line).1.as_deref(),
            Some("code_execution")
        );
    }

    #[test]
    fn separate_blocks_are_separate_paragraphs() {
        let mut reply = Reply::new(true);
        for event in [
            ChatEvent::Block,
            ChatEvent::Text("\n\nOne".into()),
            ChatEvent::Text(" more.\n".into()),
            ChatEvent::Thinking("Hm".into()),
            ChatEvent::Text("Two.".into()),
            ChatEvent::Block,
            ChatEvent::Text("Three.".into()),
            ChatEvent::Thinking("m".into()),
        ] {
            reply.apply(event).unwrap();
        }
        assert_eq!(reply.text, "One more.\n\nTwo.\n\nThree.");
        assert_eq!(reply.thinking, "Hm\n\nm");
    }

    #[test]
    fn web_tools_are_known_under_every_name() {
        for name in [
            "WebSearch",
            "WebFetch",
            "web_search",
            "websearch",
            "Web search:",
        ] {
            assert!(is_web_tool(name), "{name}");
        }
        for name in ["", "Bash", "search_tool", "websearch_and_run"] {
            assert!(!is_web_tool(name), "{name}");
        }
    }
}
