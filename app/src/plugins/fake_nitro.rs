//! FakeNitro (Vencord `src/plugins/fakeNitro/index.tsx`, GPL-3.0-or-later): the text rules of its emoji and sticker
//! bypasses. A custom emoji the account may not use, or a sticker it may not send, goes out as its CDN link instead;
//! an incoming message that holds such a link is read back as the emoji or sticker. These are the string and URL rules
//! only, with no stores and no settings, so the caller passes the account's answers in.
//!
//! The stream quality part lives in `ui/plugin_hooks/fake_nitro.rs`; this module is used by that hook.

use regex::Regex;
use std::sync::OnceLock;

/// `/\/emojis\/(\d+?)\.(png|webp|gif)/`: a custom emoji's CDN link.
pub(crate) fn emoji_link_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"/emojis/(\d+)\.(png|webp|gif)").expect("emoji link regex"))
}

/// `/\/stickers\/(\d+?)\./`: a sticker's CDN link.
pub(crate) fn sticker_link_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"/stickers/(\d+)\.").expect("sticker link regex"))
}

/// `/\/attachments\/\d+?\/\d+?\/(\d+?)\.gif/`: an uploaded file whose name is a sticker's id.
pub(crate) fn gif_attachment_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"/attachments/\d+/\d+/(\d+)\.gif").expect("gif attachment regex"))
}

/// `/\[.+?\]\((https?:\/\/.+?)\)/`: a masked link.
fn hyperlink_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[.+?\]\((https?://.+?)\)").expect("hyperlink regex"))
}

/// `^\[.+?\]\((https?:\/\/.+?)\)$`: a message that is only a masked link.
fn hyperlink_only_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\[.+?\]\((https?://.+?)\)$").expect("hyperlink only regex"))
}

/// `/(?<!\\)<a?:(?:\w+):(\d+)>/ig`, without the lookbehind (the caller skips an escaped token).
fn emoji_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<a?:([A-Za-z0-9_]+):(\d+)>").expect("emoji token regex"))
}

/// A custom emoji a link names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EmojiLink {
    pub id: u64,
    /// The extension is `gif`, or the query says `animated=true`.
    pub animated: bool,
}

/// What the token rewrite needs to know about an emoji of the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EmojiInfo {
    pub name: String,
    pub animated: bool,
    /// The account may use it as it is, so the token stays.
    pub usable: bool,
}

/// The content after a rewrite, and whether any token or link was replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rewrite {
    pub content: String,
    pub faked: bool,
}

impl Rewrite {
    fn unchanged(content: &str) -> Self {
        Self {
            content: content.to_owned(),
            faked: false,
        }
    }
}

/// The CDN link an emoji is sent as: `IconUtils.getEmojiURL` with `size`, `name` and `lossless` set.
pub(crate) fn emoji_link(id: u64, animated: bool, size: u32, name: &str) -> String {
    let animated = if animated { "&animated=true" } else { "" };
    format!(
        "https://cdn.discordapp.com/emojis/{id}.webp?size={size}{animated}&name={}&lossless=true",
        crate::plugins::encode_query_component(name)
    )
}

/// The CDN link a sticker is sent as (`getStickerLink`): `.gif` for GIF, `.png` for every other format, with the
/// name and `lossless` set.
pub(crate) fn sticker_link(id: u64, gif: bool, size: u32, name: &str) -> String {
    let ext = if gif { "gif" } else { "png" };
    format!(
        "https://media.discordapp.net/stickers/{id}.{ext}?size={size}&name={}&lossless=true",
        crate::plugins::encode_query_component(name)
    )
}

/// `hyperLinkText` with every `{{NAME}}` replaced by the emoji or sticker's name.
pub(crate) fn hyperlink_label(text: &str, name: &str) -> String {
    text.replace("{{NAME}}", name)
}

/// `[label](url)`.
pub(crate) fn hyperlink(label: &str, url: &str) -> String {
    format!("[{label}]({url})")
}

/// `content += getWordBoundary(...) + link`: a space before the link when the content does not end in whitespace.
pub(crate) fn append_link(content: &mut String, link: &str) {
    if content
        .chars()
        .next_back()
        .is_some_and(|last| !last.is_whitespace())
    {
        content.push(' ');
    }
    content.push_str(link);
}

/// `getWordBoundary(origStr, offset)`: a space unless the character there is missing or whitespace.
fn boundary_before(content: &str, at: usize) -> &'static str {
    match content[..at].chars().next_back() {
        Some(ch) if !ch.is_whitespace() => " ",
        _ => "",
    }
}

fn boundary_after(content: &str, at: usize) -> &'static str {
    match content[at..].chars().next() {
        Some(ch) if !ch.is_whitespace() => " ",
        _ => "",
    }
}

/// `canUseEmote(e, channelId) e.type === 0`: custom emoji tokens only; unicode stays.
///
/// The original's role-subscription and managed (Twitch) emoji branches need `roles` and `managed`, which the emoji
/// model here does not keep.
///
/// Rewrites every `<:name:id>`/`<a:name:id>` token of an emoji of the store the account may not use, as `preSend` and
/// `preEdit` do. The token's own name is not used for the match, as the original's edit listener matches on the id.
pub(crate) fn rewrite_emoji(
    content: &str,
    hyperlinks: bool,
    hyperlink_text: &str,
    size: u32,
    lookup: impl Fn(u64) -> Option<EmojiInfo>,
) -> Rewrite {
    let mut out = String::with_capacity(content.len());
    let mut last = 0;
    let mut faked = false;
    for token in emoji_token_regex().captures_iter(content) {
        let whole = token.get(0).expect("the whole token");
        // `(?<!\\)`: an escaped token stays as written.
        if whole.start() > 0 && content.as_bytes()[whole.start() - 1] == b'\\' {
            continue;
        }
        let Some(id) = token.get(2).and_then(|id| id.as_str().parse::<u64>().ok()) else {
            continue;
        };
        let Some(info) = lookup(id) else {
            continue;
        };
        if info.usable {
            continue;
        }
        let url = emoji_link(id, info.animated, size, &info.name);
        let label = hyperlink_label(hyperlink_text, &info.name);
        let link = if hyperlinks {
            hyperlink(&label, &url)
        } else {
            url
        };
        out.push_str(&content[last..whole.start()]);
        out.push_str(boundary_before(content, whole.start()));
        out.push_str(&link);
        out.push_str(boundary_after(content, whole.end()));
        last = whole.end();
        faked = true;
    }
    if !faked {
        return Rewrite::unchanged(content);
    }
    out.push_str(&content[last..]);
    Rewrite {
        content: out,
        faked,
    }
}

/// `getStickerContentItems(message.content)`: the whitespace-separated words a sticker link may be drawn from.
///
/// With `transformCompoundSentence` every word counts; otherwise only a message of one word, or a single masked link.
/// A word that holds `<http` is a link the sender masked to suppress its embed, and stays a plain link.
pub(crate) fn sticker_content_items(content: &str, compound: bool) -> Vec<&str> {
    // `content.split(/\s/)` keeps the empty strings between consecutive whitespace, as this does.
    let items: Vec<&str> = content.split(char::is_whitespace).collect();
    let selected: Vec<&str> = if compound || items.len() == 1 {
        items
    } else if hyperlink_only_regex().is_match(content) {
        vec![content]
    } else {
        Vec::new()
    };
    selected
        .into_iter()
        .filter(|item| {
            if item.contains("<http") {
                return false;
            }
            compound || item.starts_with("http") || hyperlink_regex().is_match(item)
        })
        .collect()
}

/// The `name` query of a link, as `parseUrl(item)?.searchParams.get("name")` reads it.
pub(crate) fn link_name(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    parsed
        .query_pairs()
        .find(|(key, _)| key == "name")
        .map(|(_, value)| value.into_owned())
}

/// `fakeNitroEmojiRegex` over a link: the emoji it names.
pub(crate) fn emoji_in_link(url: &str) -> Option<EmojiLink> {
    let caps = emoji_link_regex().captures(url)?;
    let id = caps.get(1)?.as_str().parse().ok()?;
    let gif = caps.get(2).is_some_and(|ext| ext.as_str() == "gif");
    let animated = gif
        || url::Url::parse(url).ok().is_some_and(|parsed| {
            parsed
                .query_pairs()
                .any(|(key, value)| key == "animated" && value == "true")
        });
    Some(EmojiLink { id, animated })
}

/// Whether a `/stickers/{id}.` link names the moving `.gif` file (`getStickerLink`'s GIF form).
pub(crate) fn sticker_link_is_gif(url: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/stickers/\d+\.gif").expect("gif sticker regex"));
    re.is_match(url)
}

/// `getStickerId(url)` for a `/stickers/{id}.` link.
pub(crate) fn sticker_in_link(url: &str) -> Option<u64> {
    sticker_link_regex()
        .captures(url)?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

/// `getGifSticker(url)`'s id: an attachment named `{sticker id}.gif` (the store decides whether it is a sticker).
pub(crate) fn sticker_in_gif_attachment(url: &str) -> Option<u64> {
    gif_attachment_regex()
        .captures(url)?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

/// `hyperLinkOnlyRegex.test(content)`.
pub(crate) fn hyperlink_only(content: &str) -> bool {
    hyperlink_only_regex().is_match(content)
}

/// `item.match(hyperLinkRegex)?.[1]`: the target of a word that holds a masked link.
pub(crate) fn hyperlink_target(item: &str) -> Option<&str> {
    hyperlink_regex()
        .captures(item)
        .and_then(|caps| caps.get(1))
        .map(|target| target.as_str())
}

/// `StickersStore.getStickerById(id)?.name ?? parseUrl(item)?.searchParams.get("name") ?? "FakeNitroSticker"`.
pub(crate) fn sticker_display_name(store: Option<String>, query: Option<String>) -> String {
    store
        .or(query)
        .unwrap_or_else(|| "FakeNitroSticker".to_owned())
}

/// The name an emoji link draws with: the store's, else `name` from the query, else `FakeNitroEmoji`.
pub(crate) fn emoji_name(store: Option<String>, query: Option<String>) -> String {
    store
        .or(query)
        .unwrap_or_else(|| "FakeNitroEmoji".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, animated: bool, usable: bool) -> EmojiInfo {
        EmojiInfo {
            name: name.to_owned(),
            animated,
            usable,
        }
    }

    #[test]
    fn the_cdn_links_carry_their_size_name_and_lossless_flag() {
        assert_eq!(
            emoji_link(123, true, 48, "party blob"),
            "https://cdn.discordapp.com/emojis/123.webp?size=48&animated=true&name=party%20blob&lossless=true"
        );
        assert_eq!(
            sticker_link(456, true, 160, "cat wave"),
            "https://media.discordapp.net/stickers/456.gif?size=160&name=cat%20wave&lossless=true"
        );
        assert_eq!(
            sticker_link(456, false, 512, "cat"),
            "https://media.discordapp.net/stickers/456.png?size=512&name=cat&lossless=true"
        );
    }

    #[test]
    fn unusable_emoji_tokens_become_links_with_the_original_s_word_boundaries() {
        let lookup = |id: u64| match id {
            1 => Some(info("wave", false, false)),
            2 => Some(info("dance", true, true)),
            _ => None,
        };
        let rewrite = rewrite_emoji(
            "hi <:wave:1> there <a:dance:2> <:unknown:9>",
            true,
            "{{NAME}}",
            48,
            lookup,
        );
        assert!(rewrite.faked);
        assert_eq!(
            rewrite.content,
            "hi [wave](https://cdn.discordapp.com/emojis/1.webp?size=48&name=wave&lossless=true) there <a:dance:2> <:unknown:9>"
        );
        // No hyperlink: the bare URL.
        let bare = rewrite_emoji("<:wave:1>", false, "{{NAME}}", 64, lookup);
        assert_eq!(
            bare.content,
            "https://cdn.discordapp.com/emojis/1.webp?size=64&name=wave&lossless=true"
        );
    }

    #[test]
    fn an_escaped_token_and_one_of_an_unknown_id_stay_as_written() {
        let lookup = |id: u64| (id == 1).then(|| info("wave", false, false));
        let rewrite = rewrite_emoji(r"\<:wave:1> <:wave:2>", true, "{{NAME}}", 48, lookup);
        assert_eq!(rewrite.content, r"\<:wave:1> <:wave:2>");
        assert!(!rewrite.faked);
    }

    #[test]
    fn a_sticker_link_is_read_from_its_path_and_from_a_gif_attachment() {
        assert_eq!(
            sticker_in_link("https://media.discordapp.net/stickers/789.png?size=160"),
            Some(789)
        );
        assert_eq!(
            sticker_in_link("https://media.discordapp.net/stickers/789.gif?size=160&name=x"),
            Some(789)
        );
        assert_eq!(
            sticker_in_gif_attachment("https://cdn.discordapp.com/attachments/1/2/789.gif"),
            Some(789)
        );
        assert_eq!(
            sticker_in_gif_attachment("https://cdn.discordapp.com/attachments/1/2/789.webp"),
            None
        );
        assert_eq!(
            link_name("https://x.test/a?size=160&name=cat%20wave"),
            Some("cat wave".to_owned())
        );
    }

    #[test]
    fn an_emoji_link_reads_its_id_and_animation() {
        assert_eq!(
            emoji_in_link("https://cdn.discordapp.com/emojis/1.webp?size=48"),
            Some(EmojiLink {
                id: 1,
                animated: false
            })
        );
        assert_eq!(
            emoji_in_link("https://cdn.discordapp.com/emojis/2.gif?size=48"),
            Some(EmojiLink {
                id: 2,
                animated: true
            })
        );
        assert_eq!(
            emoji_in_link("https://cdn.discordapp.com/emojis/3.webp?size=48&animated=true"),
            Some(EmojiLink {
                id: 3,
                animated: true
            })
        );
        assert_eq!(
            emoji_in_link("https://cdn.discordapp.com/avatars/3.png"),
            None
        );
    }

    #[test]
    fn sticker_words_follow_the_single_message_and_compound_rules() {
        let url = "https://media.discordapp.net/stickers/7.png?size=160";
        assert_eq!(sticker_content_items(url, false), vec![url]);
        assert!(sticker_content_items(&format!("{url} hello"), false).is_empty());
        assert_eq!(
            sticker_content_items(&format!("{url} hello"), true),
            vec![url, "hello"]
        );
        // A masked link alone, with a label holding a space, counts as the message.
        let masked = format!("[a cat]({url})");
        assert_eq!(sticker_content_items(&masked, false), vec![masked.as_str()]);
        // A masked link suppresses its embed, so it stays a plain link.
        let masked_url = "<https://media.discordapp.net/stickers/7.png?size=160>";
        assert!(sticker_content_items(masked_url, true).is_empty());
    }

    #[test]
    fn a_link_is_appended_after_a_space_only_when_a_word_ends_the_content() {
        let mut content = String::new();
        append_link(&mut content, "link");
        assert_eq!(content, "link");
        let mut content = "hi ".to_owned();
        append_link(&mut content, "link");
        assert_eq!(content, "hi link");
        let mut content = "hi".to_owned();
        append_link(&mut content, "link");
        assert_eq!(content, "hi link");
    }

    #[test]
    fn the_hyperlink_text_replaces_every_name_placeholder() {
        assert_eq!(hyperlink_label("{{NAME}}!", "cat"), "cat!");
        assert_eq!(
            hyperlink_label("a {{NAME}} b {{NAME}}", "cat"),
            "a cat b cat"
        );
        assert_eq!(
            hyperlink("cat", "https://x.test/a"),
            "[cat](https://x.test/a)"
        );
    }

    #[test]
    fn a_missing_store_name_falls_back_to_the_query_then_the_original_s_words() {
        assert_eq!(
            sticker_display_name(Some("store".to_owned()), Some("query".to_owned())),
            "store"
        );
        assert_eq!(
            sticker_display_name(None, Some("query".to_owned())),
            "query"
        );
        assert_eq!(
            sticker_display_name(None, None),
            "FakeNitroSticker".to_owned()
        );
        assert_eq!(emoji_name(None, None), "FakeNitroEmoji");
        assert_eq!(emoji_name(Some("a".to_owned()), Some("b".to_owned())), "a");
    }
}
