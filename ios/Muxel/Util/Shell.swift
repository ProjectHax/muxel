import Foundation

/// Minimal POSIX shell quoting for building remote command lines sent over an SSH
/// exec channel. Single-quote everything and escape embedded single quotes the
/// standard way (`'\''`), so arbitrary arguments (paths, tmux targets) are safe.
///
/// A backslash goes outside the quotes too, as `\\`. The host runs the command in
/// the user's login shell, and fish reads `\'` and `\\` inside single quotes as
/// escapes, so a quoted backslash in front of the closing quote would leave the
/// string open and the rest of the line would run as commands. Outside the quotes
/// fish and POSIX shells agree. Same as desktop's `sh_quote`.
enum Shell {
    static func quote(_ s: String) -> String {
        var out = "'"
        // By scalar: a quote or backslash with a combining mark after it is one
        // character to Swift, and still a quote or backslash to the shell.
        for scalar in s.unicodeScalars {
            switch scalar {
            case "'": out += "'\\''"
            case "\\": out += "'\\\\'"
            default: out.unicodeScalars.append(scalar)
            }
        }
        return out + "'"
    }

    /// Join a program + args into a single shell command line, each part quoted.
    static func command(_ parts: [String]) -> String {
        parts.map(quote).joined(separator: " ")
    }

    /// Split a command line into shell words — the decoding inverse of `command(_:)`,
    /// used for the launch sheet's custom command. Whitespace separates words;
    /// single quotes are literal (no escapes inside); double quotes group, with
    /// backslash escaping `\` and `"` inside; a backslash outside quotes escapes the
    /// next character. Adjacent segments concatenate into one word (`a"b c"` →
    /// `ab c`). Returns nil on an unbalanced quote or a trailing backslash.
    ///
    /// For quote-free input this matches Rust's `split_whitespace` (desktop's
    /// `parse_args`): any whitespace run separates, leading/trailing is ignored.
    static func splitWords(_ line: String) -> [String]? {
        var words: [String] = []
        var current = ""
        var inWord = false
        var i = line.startIndex

        func flush() {
            if inWord {
                words.append(current)
                current = ""
                inWord = false
            }
        }

        while i < line.endIndex {
            let ch = line[i]
            switch ch {
            case " ", "\t", "\n", "\r":
                flush()
                i = line.index(after: i)
            case "'":
                inWord = true
                i = line.index(after: i)
                guard let close = line[i...].firstIndex(of: "'") else { return nil }
                current += line[i..<close]
                i = line.index(after: close)
            case "\"":
                inWord = true
                i = line.index(after: i)
                var closed = false
                while i < line.endIndex {
                    let c = line[i]
                    if c == "\\" {
                        let next = line.index(after: i)
                        guard next < line.endIndex else { return nil }
                        let escaped = line[next]
                        if escaped == "\"" || escaped == "\\" {
                            current.append(escaped)
                        } else {
                            // POSIX keeps the backslash when it doesn't escape
                            // anything special inside double quotes.
                            current.append(c)
                            current.append(escaped)
                        }
                        i = line.index(after: next)
                    } else if c == "\"" {
                        closed = true
                        i = line.index(after: i)
                        break
                    } else {
                        current.append(c)
                        i = line.index(after: i)
                    }
                }
                guard closed else { return nil }
            case "\\":
                inWord = true
                let next = line.index(after: i)
                guard next < line.endIndex else { return nil }
                current.append(line[next])
                i = line.index(after: next)
            default:
                inWord = true
                current.append(ch)
                i = line.index(after: i)
            }
        }
        flush()
        return words
    }
}
