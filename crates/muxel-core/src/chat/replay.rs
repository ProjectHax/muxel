//! The prompt that carries a conversation into a session that hasn't seen it.

use super::{ChatMessage, Role};

/// How much of the conversation is sent along, in bytes. The oldest messages are
/// left out first.
pub const REPLAY_MAX_BYTES: usize = 200_000;

/// `text` with the text files sent with it after it.
pub fn with_files(text: &str, files: &[(String, String)]) -> String {
    let mut out = text.trim_end().to_string();
    for (name, content) in files {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let name = name.replace(['"', '<', '>', '\n'], "_");
        out.push_str(&format!(
            "<file name=\"{name}\">\n{}\n</file>",
            content.trim_end_matches('\n')
        ));
    }
    out
}

/// `prompt`, after the conversation in `earlier`. `sent` gives the text a message
/// was sent with, its files included. At most `max` bytes of conversation go
/// along: whole messages, the latest ones. The latest message is cut rather than
/// left out when it alone is over the limit.
pub fn replay_prompt(
    earlier: &[ChatMessage],
    prompt: &str,
    max: usize,
    sent: impl Fn(&ChatMessage) -> String,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut used = 0;
    let mut left_out = false;
    for message in earlier.iter().rev() {
        let mut text = sent(message);
        for image in message
            .attachments
            .iter()
            .filter(|a| a.kind == super::AttachmentKind::Image)
        {
            text.push_str(&format!("\n[image: {}]", image.name));
        }
        let text = text.trim();
        // A reply that failed before it said anything.
        if text.is_empty() {
            continue;
        }
        let room = max.saturating_sub(used);
        let text = if text.len() <= room {
            text
        } else {
            left_out = true;
            if !parts.is_empty() || room == 0 {
                break;
            }
            let mut start = text.len() - room;
            while !text.is_char_boundary(start) {
                start += 1;
            }
            &text[start..]
        };
        used += text.len();
        let who = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        parts.push(format!("<{who}>\n{text}\n</{who}>"));
    }
    if parts.is_empty() {
        return prompt.to_string();
    }
    if left_out {
        parts.push("[Earlier messages were left out.]".into());
    }
    parts.reverse();
    format!(
        "This continues an earlier conversation. Here it is so far. Use it as context, and don't \
         mention that it was included.\n\n<conversation>\n{}\n</conversation>\n\nThe user's next \
         message:\n\n{prompt}",
        parts.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::{replay_prompt, with_files};
    use crate::chat::{Attachment, AttachmentKind, ChatMessage, ChatPicks, Harness};

    fn user(text: &str) -> ChatMessage {
        ChatMessage::user(text.into(), Vec::new(), 0)
    }

    fn reply(text: &str) -> ChatMessage {
        ChatMessage {
            text: text.into(),
            ..ChatMessage::reply(ChatPicks::new(Harness::Claude), 0)
        }
    }

    fn plain(m: &ChatMessage) -> String {
        m.text.clone()
    }

    #[test]
    fn the_conversation_comes_before_the_new_message_in_order() {
        let out = replay_prompt(
            &[user("one"), reply("two"), user("three"), reply("")],
            "four",
            1000,
            plain,
        );
        let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("{s} in {out}"));
        assert!(at("<user>\none\n</user>") < at("<assistant>\ntwo\n</assistant>"));
        assert!(at("two") < at("three"));
        assert!(out.ends_with("four"));
        // A reply that never said anything isn't there.
        assert_eq!(out.matches("<assistant>").count(), 1);
        assert!(!out.contains("left out"));
    }

    #[test]
    fn with_nothing_said_before_the_message_goes_as_it_is() {
        assert_eq!(replay_prompt(&[], "hi", 1000, plain), "hi");
        assert_eq!(replay_prompt(&[reply("")], "hi", 1000, plain), "hi");
    }

    #[test]
    fn the_oldest_messages_are_left_out_first() {
        let messages: Vec<_> = (0..10).map(|n| user(&format!("message-{n}-"))).collect();
        let out = replay_prompt(&messages, "next", 25, plain);
        assert!(out.contains("message-9-") && out.contains("message-8-"));
        assert!(!out.contains("message-7-"), "{out}");
        assert!(out.contains("Earlier messages were left out"));
    }

    #[test]
    fn a_latest_message_over_the_limit_is_cut_at_a_character() {
        let out = replay_prompt(&[user("old"), user(&"é".repeat(100))], "next", 31, plain);
        assert_eq!(out.matches('é').count(), 15);
        assert!(!out.contains("old"));
    }

    #[test]
    fn an_image_is_named_where_it_was_sent() {
        let mut message = user("look");
        message.attachments.push(Attachment {
            name: "cat.png".into(),
            file: "1.png".into(),
            kind: AttachmentKind::Image,
            mime: "image/png".into(),
        });
        assert!(replay_prompt(&[message], "next", 1000, plain).contains("look\n[image: cat.png]"));
    }

    #[test]
    fn text_files_follow_the_message_under_their_names() {
        assert_eq!(with_files("hi\n", &[]), "hi");
        assert_eq!(
            with_files("hi", &[("a\"b.txt".into(), "one\ntwo\n".into())]),
            "hi\n\n<file name=\"a_b.txt\">\none\ntwo\n</file>"
        );
        assert!(with_files("", &[("a".into(), "x".into())]).starts_with("<file"));
    }
}
