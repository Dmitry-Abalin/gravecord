//! FakeNitro (Vencord `src/plugins/fakeNitro/index.tsx`, GPL-3.0-or-later): its stream quality part
//! (`enableStreamQualityBypass`) and its emoji and sticker bypasses.
//!
//! The stream part: `canStreamQuality` of module 722178 answers yes, so the account counts as having
//! `STREAM_MID_QUALITY` and `STREAM_HIGH_QUALITY` and every row of the Go Live quality table (module 753070) is open,
//! and the rows' `guildPremiumTier` stops mattering, as the original's patch that removes it from the table. The
//! encoder then runs the pair as the pinned client does for a Nitro account (1440p 60 or Source at 9 Mb/s).
//!
//! The emoji and sticker parts: a custom emoji the account may not use, or a sticker it may not send, goes out as its
//! CDN link instead (`preSend` and `preEdit` of the original); an incoming link is read back as the emoji or sticker
//! (`transformAst`, `patchFakeNitroStickers`, `shouldIgnoreEmbed` and `filterAttachments`). The pure string and URL
//! rules are in `crate::plugins::fake_nitro`; this file holds the settings, the stores and the send and receive
//! wiring. An APNG sticker goes out as its still `.png` link: the original turns it into a GIF upload, which is not
//! built yet.

use crate::plugins::State;
use crate::plugins::fake_nitro as rules;
use crate::ui::Root;
use dc_markdown::{Block, Kind, Span, parse};
use dc_state::stickers::{Format, Sendability, StickersStore};
use dc_state::{Attachment, Embed, Id, Message, Stores};
use std::collections::HashSet;

const ID: &str = "FakeNitro";

/// `DEFAULT_EMOJI_SIZE` and `DEFAULT_STICKER_SIZE` of the original.
const DEFAULT_EMOJI_SIZE: u64 = 48;
const DEFAULT_STICKER_SIZE: u64 = 160;

/// `canStreamQuality` answers yes while the plugin and its stream setting are on.
pub(in crate::ui) fn fake_nitro_stream_quality() -> bool {
    !crate::plugins::bypassed() && crate::plugins::with(stream_quality_in)
}

fn stream_quality_in(state: &State) -> bool {
    state.is_on(ID) && state.value(ID, "enableStreamQualityBypass").as_bool() == Some(true)
}

/// `disableEmbedPermissionCheck`: on means the "Hold on!" question does not come again.
pub(in crate::ui) fn embed_check_off() -> bool {
    crate::plugins::with(|state| {
        state.value(ID, "disableEmbedPermissionCheck").as_bool() == Some(true)
    })
}

/// The box in the question writes the setting, as the original's `checkboxProps` does (`ui/destructive.rs`).
pub(in crate::ui) fn set_embed_check_off(off: bool) {
    crate::plugins::update(|state| {
        state.set_value(ID, "disableEmbedPermissionCheck", &serde_json::json!(off));
    });
}

/// The settings an outgoing emoji rewrite reads.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EmojiSend {
    hyperlinks: bool,
    text: String,
    size: u32,
}

fn emoji_send_in(state: &State) -> Option<EmojiSend> {
    if !state.is_on(ID) || state.value(ID, "enableEmojiBypass").as_bool() != Some(true) {
        return None;
    }
    Some(EmojiSend {
        hyperlinks: state.value(ID, "useEmojiHyperLinks").as_bool() == Some(true),
        text: state
            .value(ID, "hyperLinkText")
            .as_str()
            .unwrap_or("{{NAME}}")
            .to_owned(),
        size: state
            .value(ID, "emojiSize")
            .as_u64()
            .unwrap_or(DEFAULT_EMOJI_SIZE) as u32,
    })
}

/// The settings an outgoing sticker link reads.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StickerSend {
    hyperlinks: bool,
    text: String,
    size: u32,
}

fn sticker_send_in(state: &State) -> Option<StickerSend> {
    if !state.is_on(ID) || state.value(ID, "enableStickerBypass").as_bool() != Some(true) {
        return None;
    }
    Some(StickerSend {
        hyperlinks: state.value(ID, "useStickerHyperLinks").as_bool() == Some(true),
        text: state
            .value(ID, "hyperLinkText")
            .as_str()
            .unwrap_or("{{NAME}}")
            .to_owned(),
        size: state
            .value(ID, "stickerSize")
            .as_u64()
            .unwrap_or(DEFAULT_STICKER_SIZE) as u32,
    })
}

/// `enableEmojiBypass`: the composer's picker stops locking custom emojis while it is on.
pub(in crate::ui) fn emoji_bypass() -> bool {
    !crate::plugins::bypassed() && crate::plugins::with(emoji_bypass_in)
}

fn emoji_bypass_in(state: &State) -> bool {
    state.is_on(ID) && state.value(ID, "enableEmojiBypass").as_bool() == Some(true)
}

/// `enableStickerBypass`: the picker treats guild stickers as sendable while it is on.
pub(in crate::ui) fn sticker_bypass() -> bool {
    !crate::plugins::bypassed() && crate::plugins::with(sticker_bypass_in)
}

fn sticker_bypass_in(state: &State) -> bool {
    state.is_on(ID) && state.value(ID, "enableStickerBypass").as_bool() == Some(true)
}

/// The settings the receive side reads (`transformEmojis`, `transformStickers` and the compound sentence rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReceiveSettings {
    emojis: bool,
    stickers: bool,
    compound: bool,
}

fn receive_settings_in(state: &State) -> Option<ReceiveSettings> {
    if !state.is_on(ID) {
        return None;
    }
    Some(ReceiveSettings {
        emojis: state.value(ID, "transformEmojis").as_bool() == Some(true),
        stickers: state.value(ID, "transformStickers").as_bool() == Some(true),
        compound: state.value(ID, "transformCompoundSentence").as_bool() == Some(true),
    })
}

fn receive_settings() -> Option<ReceiveSettings> {
    if crate::plugins::bypassed() {
        return None;
    }
    crate::plugins::with(receive_settings_in)
}

/// `getStickerId(url)` over the stores: a `/stickers/{id}.` link, or a GIF attachment named after a known sticker.
fn sticker_id_of(url: &str, stickers: &StickersStore) -> Option<u64> {
    if let Some(id) = rules::sticker_in_link(url) {
        return Some(id);
    }
    let id = rules::sticker_in_gif_attachment(url)?;
    stickers.sticker(id).map(|_| id)
}

/// `EmojiStore.getCustomEmojiById(id)?.name`: the emoji is looked up in every guild the stores know.
fn emoji_store_name(stores: &Stores, id: u64) -> Option<String> {
    stores
        .guilds
        .iter()
        .flat_map(|guild| &guild.emojis)
        .find(|emoji| emoji.id == id)
        .map(|emoji| emoji.name.clone())
}

/// `getFakeSticker(item)` for a `/stickers/{id}` link: the store's name, else the link's `name`, else the fallback.
fn link_sticker_name(stores: &Stores, id: u64, query: Option<String>) -> String {
    let store = stores
        .stickers
        .sticker(id)
        .map(|sticker| sticker.name.clone());
    rules::sticker_display_name(store, query)
}

/// `patchFakeNitroStickers`: the fake stickers a message adds beside `sticker_items`.
pub(in crate::ui) fn fake_sticker_items(
    message: &Message,
    stores: &Stores,
) -> Vec<(Id, String, u64)> {
    let Some(settings) = receive_settings() else {
        return Vec::new();
    };
    if !settings.stickers {
        return Vec::new();
    }
    let mut out: Vec<(Id, String, u64)> = Vec::new();
    for item in rules::sticker_content_items(&message.content, settings.compound) {
        if let Some(id) = rules::sticker_in_link(item) {
            let name = link_sticker_name(stores, id, rules::link_name(item));
            // The store knows the sticker's real format (`4` is a GIF, and animates); a link of a sticker the
            // stores do not hold is read from its `.gif` extension, else drawn as the still PNG.
            let format_type = stores.stickers.sticker(id).map_or_else(
                || {
                    if rules::sticker_link_is_gif(item) {
                        4
                    } else {
                        1
                    }
                },
                |sticker| sticker.format_type,
            );
            out.push((id, name, format_type));
        } else if let Some(id) = rules::sticker_in_gif_attachment(item)
            && let Some(sticker) = stores.stickers.sticker(id)
        {
            out.push((id, sticker.name.clone(), 2));
        }
    }
    // `gifAttachmentUrls` of `patchFakeNitroStickers`: an uploaded GIF whose name is a known sticker's id.
    for attachment in &message.attachments {
        if attachment.content_type.as_deref() != Some("image/gif") {
            continue;
        }
        if let Some(id) = rules::sticker_in_gif_attachment(&attachment.url)
            && let Some(sticker) = stores.stickers.sticker(id)
        {
            out.push((id, sticker.name.clone(), 2));
        }
    }
    out
}

/// The sticker ids a message's own content names, which `transformLink` drops the links of.
fn content_sticker_ids(content: &str, compound: bool, stores: &Stores) -> HashSet<u64> {
    rules::sticker_content_items(content, compound)
        .iter()
        .filter_map(|item| sticker_id_of(item, &stores.stickers))
        .collect()
}

/// `transformAst` over the parsed blocks: a link becomes the emoji it names, and a link that is shown as a sticker
/// is dropped. Only a paragraph is walked, as the original only recurses into `paragraph` nodes.
pub(in crate::ui) fn transform_blocks(
    blocks: Vec<Block>,
    message: &Message,
    stores: &Stores,
) -> Vec<Block> {
    transform_blocks_with(blocks, message, stores, receive_settings())
}

/// [`transform_blocks`] with the settings given, so a test can read the result without the plugin's global state.
fn transform_blocks_with(
    blocks: Vec<Block>,
    message: &Message,
    stores: &Stores,
    settings: Option<ReceiveSettings>,
) -> Vec<Block> {
    let Some(settings) = settings else {
        return blocks;
    };
    if !settings.emojis && !settings.stickers {
        return blocks;
    }
    // `!transformCompoundSentence && ast.length > 1`: a message of several blocks is left alone.
    if !settings.compound && blocks.len() > 1 {
        return blocks;
    }
    let sticker_ids = if settings.stickers {
        content_sticker_ids(&message.content, settings.compound, stores)
    } else {
        HashSet::new()
    };
    blocks
        .into_iter()
        .filter_map(|block| match block {
            Block::Paragraph(spans) => {
                // `!transformCompoundSentence && node.value.length > 1`: a paragraph of several spans is left alone.
                if !settings.compound && spans.len() > 1 {
                    return Some(Block::Paragraph(spans));
                }
                let spans = transform_spans(spans, settings, &sticker_ids, stores);
                (!spans.is_empty()).then_some(Block::Paragraph(spans))
            }
            other => Some(other),
        })
        .collect()
}

fn transform_spans(
    spans: Vec<Span>,
    settings: ReceiveSettings,
    sticker_ids: &HashSet<u64>,
    stores: &Stores,
) -> Vec<Span> {
    spans
        .into_iter()
        .filter_map(|span| transform_span(span, settings, sticker_ids, stores))
        .collect()
}

/// `transformLink(node, stickerItems)` for a link or attachment link span.
fn transform_span(
    span: Span,
    settings: ReceiveSettings,
    sticker_ids: &HashSet<u64>,
    stores: &Stores,
) -> Option<Span> {
    let target = match &span.kind {
        Kind::Link(target) | Kind::AttachmentLink(target) => target.as_str(),
        _ => return Some(span),
    };
    if settings.stickers
        && sticker_id_of(target, &stores.stickers).is_some_and(|id| sticker_ids.contains(&id))
    {
        // Only removed when the sticker is drawn, so a message never ends up blank.
        return None;
    }
    if !settings.emojis {
        return Some(span);
    }
    let Some(link) = rules::emoji_in_link(target) else {
        return Some(span);
    };
    let name = rules::emoji_name(emoji_store_name(stores, link.id), rules::link_name(target));
    Some(Span {
        text: format!(":{name}:"),
        style: span.style,
        kind: Kind::Emoji {
            name,
            id: link.id,
            animated: link.animated,
        },
    })
}

/// Whether the receive transform changes this message's text: an emoji link becomes the emoji, or a sticker link
/// is dropped because the sticker is drawn. The text then stays where the client hides it as inline media (a
/// message of one image link shows only the picture, and FakeNitro hides that embed).
pub(in crate::ui) fn transforms_message(message: &Message, stores: &Stores) -> bool {
    let Some(settings) = receive_settings() else {
        return false;
    };
    if !settings.emojis && !settings.stickers {
        return false;
    }
    let blocks = parse(&message.content);
    if !settings.compound && blocks.len() > 1 {
        return false;
    }
    transform_blocks(blocks.clone(), message, stores) != blocks
}

/// `shouldIgnoreEmbed`: an image embed of a link that is drawn as a fake emoji or sticker is not shown.
pub(in crate::ui) fn should_ignore_embed(
    embed: &Embed,
    message: &Message,
    stores: &Stores,
) -> bool {
    receive_settings()
        .is_some_and(|settings| should_ignore_embed_with(embed, message, stores, settings))
}

fn should_ignore_embed_with(
    embed: &Embed,
    message: &Message,
    stores: &Stores,
    settings: ReceiveSettings,
) -> bool {
    if embed.kind != "image" {
        return false;
    }
    let Some(url) = embed
        .url
        .as_deref()
        .or_else(|| embed.image.as_ref().map(|image| image.url.as_str()))
    else {
        return false;
    };
    let items: Vec<&str> = message.content.split(char::is_whitespace).collect();
    let only_link = rules::hyperlink_only(&message.content);
    if items.len() > 1 && !settings.compound && !only_link {
        return false;
    }
    if !settings.compound
        && !items
            .iter()
            .any(|item| *item == url || rules::hyperlink_target(item) == Some(url))
        && !only_link
    {
        return false;
    }
    (settings.emojis && rules::emoji_in_link(url).is_some())
        || (settings.stickers && sticker_id_of(url, &stores.stickers).is_some())
}

/// `filterAttachments`: a GIF uploaded under a known sticker's name is drawn as that sticker, not as a file.
pub(in crate::ui) fn hides_attachment(attachment: &Attachment, stores: &Stores) -> bool {
    let Some(settings) = receive_settings() else {
        return false;
    };
    settings.stickers
        && attachment.content_type.as_deref() == Some("image/gif")
        && rules::sticker_in_gif_attachment(&attachment.url)
            .is_some_and(|id| stores.stickers.sticker(id).is_some())
}

impl Root {
    /// `preSend` and `preEdit`: a custom emoji the account may not use becomes its CDN link. Returns the rewritten
    /// content and whether anything was replaced (the original's `hasBypass`).
    pub(in crate::ui) fn fake_nitro_outgoing(&self, content: &str) -> (String, bool) {
        outgoing_with(
            self.emoji_send_settings().as_ref(),
            self.account_premium_wire(),
            content,
            &self.stores.guilds,
            self.guild,
            || self.fake_nitro_allows(dc_state::permissions::USE_EXTERNAL_EMOJIS),
        )
    }

    fn emoji_send_settings(&self) -> Option<EmojiSend> {
        if crate::plugins::bypassed() {
            return None;
        }
        crate::plugins::with(emoji_send_in)
    }

    fn sticker_send_settings(&self) -> Option<StickerSend> {
        if crate::plugins::bypassed() {
            return None;
        }
        crate::plugins::with(sticker_send_in)
    }

    /// `hasPermission(channelId, permission)`: true in a DM, else the channel's own answer.
    fn fake_nitro_allows(&self, permission: u64) -> bool {
        if self.guild.is_none() {
            return true;
        }
        self.autocomplete_channel()
            .as_ref()
            .is_none_or(|channel| self.can_in_channel(channel, permission))
    }

    /// `hasBypass && !disableEmbedPermissionCheck && !hasEmbedPerms`: the original's "Hold on!" confirmation.
    pub(in crate::ui) fn fake_nitro_embed_blocked(&self) -> bool {
        if crate::plugins::bypassed() {
            return false;
        }
        let disabled = crate::plugins::with(|state| {
            !state.is_on(ID)
                || state.value(ID, "disableEmbedPermissionCheck").as_bool() == Some(true)
        });
        !disabled && !self.fake_nitro_allows(dc_state::permissions::EMBED_LINKS)
    }

    /// Whether the staged sticker will go out as a link: every sticker the account may not send does, an APNG as
    /// its still `.png`.
    pub(in crate::ui) fn fake_nitro_sticker_would_fake(&self) -> bool {
        let Some(id) = self.sticker_ui.staged() else {
            return false;
        };
        if self.sticker_send_settings().is_none() {
            return false;
        }
        self.stores
            .stickers
            .sticker(id)
            .is_some_and(|sticker| self.fake_nitro_sticker_needs_link(sticker))
    }

    /// `stickerBypass` in `preSend`: a pack sticker is free and stays; any other the account may not send is faked.
    ///
    /// An APNG sticker goes out as its still `.png` link: the original turns it into a GIF upload, which is not built
    /// yet.
    fn fake_nitro_sticker_needs_link(&self, sticker: &dc_state::stickers::Sticker) -> bool {
        sticker_needs_link(self.account_premium_wire(), sticker, self.guild, || {
            self.fake_nitro_allows(dc_state::stickers::USE_EXTERNAL_STICKERS)
        })
    }

    /// The CDN link a sticker goes out as, when the account may not send it as a sticker. `None` when the sticker
    /// stays as it is (a pack sticker, one of the channel's guild, or one the account may send).
    pub(in crate::ui) fn fake_nitro_sticker_link(&self, id: Id) -> Option<String> {
        let settings = self.sticker_send_settings()?;
        let sticker = self.stores.stickers.sticker(id)?;
        if !self.fake_nitro_sticker_needs_link(sticker) {
            return None;
        }
        Some(sticker_link_with(&settings, sticker))
    }

    /// Appends the link of a staged sticker the account may not send and clears the staged sticker. Returns the
    /// staged id when the sticker stays staged.
    pub(in crate::ui) fn fake_nitro_append_sticker(
        &self,
        content: &mut String,
        staged: Option<Id>,
    ) -> Option<Id> {
        let Some(id) = staged else {
            return staged;
        };
        let Some(link) = self.fake_nitro_sticker_link(id) else {
            return staged;
        };
        rules::append_link(content, &link);
        None
    }
}

#[cfg(feature = "capture")]
impl Root {
    /// Capture harness step `fakenitro probe`: what a send in the open channel would do with the first emoji and the
    /// first sticker of another server, read without sending anything. Logs the account's own tier, the tier the
    /// upsells are drawn for, the composer text the emoji goes out as, the picker lock, and whether the sticker goes
    /// out as a link or as a sticker.
    ///
    /// `fakenitro seed-sticker` first puts one PNG guild sticker into the stores (memory only) for the first other
    /// server, for recordings whose servers have none.
    pub(crate) fn script_fake_nitro(&mut self, words: &[&str]) -> String {
        let here = self.guild;
        if words == ["seed-sticker"] {
            let Some(guild) = self
                .stores
                .guilds
                .iter()
                .map(|guild| guild.id)
                .find(|id| Some(*id) != here)
            else {
                return "fakenitro: no other server".to_owned();
            };
            self.stores.stickers.set_guild_stickers(
                guild,
                &serde_json::json!([{
                    "id": "1000000000000000001",
                    "name": "probe",
                    "type": 2,
                    "format_type": 1,
                    "guild_id": guild.to_string(),
                    "available": true
                }]),
            );
            return format!("fakenitro: seeded a sticker in {guild}");
        }
        if words != ["probe"] {
            return "fakenitro: probe | seed-sticker".to_owned();
        }
        let mut line = format!(
            "fakenitro: here={here:?} account={:?} upsell={:?}",
            self.account_premium_wire(),
            self.premium_wire()
        );
        let emoji = self
            .stores
            .guilds
            .iter()
            .filter(|guild| Some(guild.id) != here)
            .flat_map(|guild| guild.emojis.iter())
            .find(|emoji| emoji.available && !emoji.animated);
        match emoji {
            Some(emoji) => {
                let markup = format!("<:{}:{}>", emoji.name, emoji.id);
                let (sent, faked) = self.fake_nitro_outgoing(&markup);
                let locked = self.custom_emoji_locked(emoji.id, false);
                line.push_str(&format!(
                    " | emoji {} faked={faked} picker_locked={locked} sent={sent}",
                    emoji.id
                ));
            }
            None => line.push_str(" | emoji none"),
        }
        let sticker = self
            .stores
            .stickers
            .all_guild_stickers()
            .filter(|(guild, _)| Some(*guild) != here)
            .flat_map(|(_, stickers)| stickers.iter())
            .find(|sticker| sticker.available)
            .cloned();
        match sticker {
            Some(sticker) => {
                let sendable = self.sticker_is_sendable(&sticker);
                let link = self.fake_nitro_sticker_link(sticker.id);
                line.push_str(&format!(
                    " | sticker {} picker_sendable={sendable} {}",
                    sticker.id,
                    link.map_or_else(
                        || "sent=as-sticker".to_owned(),
                        |link| format!("sent={link}")
                    )
                ));
            }
            None => line.push_str(" | sticker none"),
        }
        line
    }
}

/// `preSend` and `preEdit` over `guilds`, with the channel in view in `here`: every custom emoji the account may not
/// use becomes its CDN link. No settings (the plugin or its emoji switch off) leaves the content as it is.
fn outgoing_with(
    settings: Option<&EmojiSend>,
    premium_type: Option<u64>,
    content: &str,
    guilds: &[dc_state::Guild],
    here: Option<Id>,
    external_allowed: impl Fn() -> bool,
) -> (String, bool) {
    let Some(settings) = settings else {
        return (content.to_owned(), false);
    };
    let rewrite = rules::rewrite_emoji(
        content,
        settings.hyperlinks,
        &settings.text,
        settings.size,
        |id| emoji_info(premium_type, guilds, here, id, &external_allowed),
    );
    (rewrite.content, rewrite.faked)
}

/// `canUseEmote(e, channelId)`: what the stores know of an emoji, for `rewrite_emoji`'s lookup.
fn emoji_info(
    premium_type: Option<u64>,
    guilds: &[dc_state::Guild],
    here: Option<Id>,
    id: u64,
    external_allowed: &impl Fn() -> bool,
) -> Option<rules::EmojiInfo> {
    let (guild, emoji) = guilds.iter().find_map(|guild| {
        guild
            .emojis
            .iter()
            .find(|emoji| emoji.id == id)
            .map(|emoji| (guild.id, emoji))
    })?;
    // `this.guildId`: the guild of the channel in view.
    let same_guild = here == Some(guild);
    Some(rules::EmojiInfo {
        name: emoji.name.clone(),
        animated: emoji.animated,
        usable: emoji.available
            && emoji_usable(premium_type, emoji.animated, same_guild, external_allowed),
    })
}

/// `canEmote` of `canUseEmote` for an available guild emoji: with Nitro (`canUseEmotes`) one of this guild, or of
/// another when the channel allows external emojis; without it a still one of this guild. `premium_type` is the tier
/// Discord gave the account (`premiumTypeActual`), never NoNitroUpsell's `premiumTypeOverride`: Discord refuses an
/// emoji the real account may not use and shows it as `:name:`.
fn emoji_usable(
    premium_type: Option<u64>,
    animated: bool,
    same_guild: bool,
    external_allowed: impl FnOnce() -> bool,
) -> bool {
    let can_use_emotes = premium_type.unwrap_or(0) > 0;
    if can_use_emotes {
        same_guild || external_allowed()
    } else {
        !animated && same_guild
    }
}

/// `stickerBypass` of `preSend`: whether a sticker goes out as a link. A pack sticker never does; any other does
/// unless it is available and either of this guild or, with Nitro (`canUseStickers`, tier 2) and external stickers
/// allowed, of another. `premium_type` is `premiumTypeActual`, never NoNitroUpsell's override: Discord refuses a
/// sticker the real account may not send.
fn sticker_needs_link(
    premium_type: Option<u64>,
    sticker: &dc_state::stickers::Sticker,
    here: Option<Id>,
    external_allowed: impl FnOnce() -> bool,
) -> bool {
    if sticker.pack_id.is_some() {
        return false;
    }
    let same_guild = sticker.guild_id.is_some() && sticker.guild_id == here;
    let can_use_stickers = premium_type.unwrap_or(0) > 1;
    let usable = sticker.available && (same_guild || (can_use_stickers && external_allowed()));
    !usable
}

/// The link a sticker goes out as: a GIF sticker keeps its moving picture; every other format is a still `.png` (an
/// APNG's first frame), optionally masked by `hyperLinkText`.
fn sticker_link_with(settings: &StickerSend, sticker: &dc_state::stickers::Sticker) -> String {
    let gif = matches!(sticker.format(), Some(Format::Gif));
    let url = rules::sticker_link(sticker.id, gif, settings.size, &sticker.name);
    if settings.hyperlinks {
        let label = rules::hyperlink_label(&settings.text, &sticker.name);
        rules::hyperlink(&label, &url)
    } else {
        url
    }
}

/// `Sendability` when the sticker bypass is on: the picker shows guild stickers as sendable, and `preSend` fakes the
/// ones the account may not really use.
pub(in crate::ui) fn unlocked_sendability(signed_in: bool) -> Option<Sendability> {
    (signed_in && sticker_bypass()).then_some(Sendability::Sendable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn with_on(id: &str) -> State {
        let mut state = State::default();
        state.set_enabled(id, true);
        state
    }

    #[test]
    fn the_stream_bypass_needs_the_plugin_and_its_setting() {
        let mut state = State::default();
        assert!(!stream_quality_in(&state));
        state.set_enabled(ID, true);
        // The original's default is on.
        assert!(stream_quality_in(&state));
        state.set_value(ID, "enableStreamQualityBypass", &Value::Bool(false));
        assert!(!stream_quality_in(&state));
        state.set_value(ID, "enableStreamQualityBypass", &Value::Bool(true));
        state.set_enabled(ID, false);
        assert!(!stream_quality_in(&state));
    }

    #[test]
    fn the_emoji_and_sticker_bypasses_read_their_own_settings() {
        let mut state = with_on(ID);
        // Defaults: both on, the sizes at the original's defaults.
        let emoji = emoji_send_in(&state).expect("emoji bypass defaults on");
        assert!(emoji.hyperlinks);
        assert_eq!(emoji.size, 48);
        assert_eq!(emoji.text, "{{NAME}}");
        let sticker = sticker_send_in(&state).expect("sticker bypass defaults on");
        assert_eq!(sticker.size, 160);

        state.set_value(ID, "emojiSize", &Value::from(64));
        state.set_value(ID, "useEmojiHyperLinks", &Value::Bool(false));
        let emoji = emoji_send_in(&state).expect("still on");
        assert_eq!(emoji.size, 64);
        assert!(!emoji.hyperlinks);

        state.set_value(ID, "enableEmojiBypass", &Value::Bool(false));
        assert!(emoji_send_in(&state).is_none());
        assert!(sticker_send_in(&state).is_some());

        state.set_enabled(ID, false);
        assert!(sticker_send_in(&state).is_none());
    }

    #[test]
    fn the_receive_settings_need_the_plugin_and_read_the_three_switches() {
        let mut state = State::default();
        assert!(receive_settings_in(&state).is_none());
        state.set_enabled(ID, true);
        let settings = receive_settings_in(&state).expect("on");
        assert!(settings.emojis && settings.stickers);
        assert!(!settings.compound);
        state.set_value(ID, "transformCompoundSentence", &Value::Bool(true));
        assert!(receive_settings_in(&state).unwrap().compound);
        state.set_value(ID, "transformEmojis", &Value::Bool(false));
        state.set_value(ID, "transformStickers", &Value::Bool(false));
        let settings = receive_settings_in(&state).unwrap();
        assert!(!settings.emojis && !settings.stickers);
    }

    #[test]
    fn the_picker_unlocks_only_with_the_plugin_and_its_own_switch() {
        let mut state = State::default();
        assert!(!emoji_bypass_in(&state));
        state.set_enabled(ID, true);
        assert!(emoji_bypass_in(&state));
        assert!(sticker_bypass_in(&state));
        state.set_value(ID, "enableEmojiBypass", &Value::Bool(false));
        assert!(!emoji_bypass_in(&state));
        assert!(sticker_bypass_in(&state));
        state.set_enabled(ID, false);
        assert!(!sticker_bypass_in(&state));
    }

    /// The four plugin combinations: (FakeNitro, NoNitroUpsell).
    const COMBINATIONS: [(bool, bool); 4] =
        [(false, false), (true, false), (false, true), (true, true)];

    fn plugins(fake_nitro: bool, no_upsell: bool) -> State {
        let mut state = State::default();
        state.set_enabled(ID, fake_nitro);
        state.set_enabled("NoNitroUpsell", no_upsell);
        state
    }

    /// The tier NoNitroUpsell draws the upsells for (`premiumTypeOverride ?? premiumType`), as `Root::premium_wire`.
    fn upsell_tier(state: &State, premium_type: Option<u64>) -> Option<u64> {
        super::super::premium_type_override_in(state).or(premium_type)
    }

    /// The channel in view is in guild 10; `:far:` (id 7) is an emoji of guild 20.
    fn two_guilds() -> Vec<dc_state::Guild> {
        let guild = |id: Id, emoji: Id, name: &str| dc_state::Guild {
            id,
            emojis: vec![dc_state::GuildEmoji {
                id: emoji,
                name: name.to_owned(),
                animated: false,
                available: true,
            }],
            ..Default::default()
        };
        vec![guild(10, 6, "near"), guild(20, 7, "far")]
    }

    const FAR_EMOJI: &str = "<:far:7>";

    fn send_emoji(state: &State, premium_type: Option<u64>, content: &str) -> (String, bool) {
        outgoing_with(
            emoji_send_in(state).as_ref(),
            premium_type,
            content,
            &two_guilds(),
            Some(10),
            || true,
        )
    }

    fn far_sticker() -> dc_state::stickers::Sticker {
        dc_state::stickers::Sticker::from_value(&serde_json::json!({
            "id": "8",
            "name": "far",
            "type": 2,
            "format_type": 1,
            "guild_id": "20",
            "available": true
        }))
        .expect("a guild sticker")
    }

    /// What a staged `far` sticker goes out as in guild 10: `Some(link)` when FakeNitro fakes it, `None` when it is
    /// sent as a sticker.
    fn send_sticker(state: &State, premium_type: Option<u64>) -> Option<String> {
        let settings = sticker_send_in(state)?;
        let sticker = far_sticker();
        sticker_needs_link(premium_type, &sticker, Some(10), || true)
            .then(|| sticker_link_with(&settings, &sticker))
    }

    #[test]
    fn an_emoji_from_another_server_is_faked_by_the_real_tier_whatever_no_nitro_upsell_says() {
        for (fake_nitro, no_upsell) in COMBINATIONS {
            let state = plugins(fake_nitro, no_upsell);
            // A free account: NoNitroUpsell reads it as Nitro only for the upsells.
            assert_eq!(
                upsell_tier(&state, None),
                no_upsell.then_some(2),
                "{fake_nitro} {no_upsell}"
            );
            let (content, faked) = send_emoji(&state, None, FAR_EMOJI);
            assert_eq!(faked, fake_nitro, "{fake_nitro} {no_upsell}");
            if fake_nitro {
                assert!(
                    content.contains("cdn.discordapp.com/emojis/7.") && content.contains("far"),
                    "{content}"
                );
            } else {
                assert_eq!(content, FAR_EMOJI);
            }
            // The emoji of the channel's own guild needs no link.
            assert!(!send_emoji(&state, None, "<:near:6>").1);
            // With real Nitro nothing is faked.
            assert!(!send_emoji(&state, Some(2), FAR_EMOJI).1);
        }
        // The spoofed tier would have sent the emoji raw, which Discord shows as `:far:`.
        let both = plugins(true, true);
        assert!(!send_emoji(&both, upsell_tier(&both, None), FAR_EMOJI).1);
    }

    #[test]
    fn a_sticker_from_another_server_is_faked_by_the_real_tier_whatever_no_nitro_upsell_says() {
        for (fake_nitro, no_upsell) in COMBINATIONS {
            let state = plugins(fake_nitro, no_upsell);
            let sent = send_sticker(&state, None);
            assert_eq!(sent.is_some(), fake_nitro, "{fake_nitro} {no_upsell}");
            if let Some(link) = sent {
                assert!(
                    link.contains("media.discordapp.net/stickers/8.png"),
                    "{link}"
                );
            }
            // Nitro Classic (1) is not enough for stickers everywhere; Nitro (2) is.
            assert_eq!(send_sticker(&state, Some(1)).is_some(), fake_nitro);
            assert_eq!(send_sticker(&state, Some(2)), None);
        }
        // The spoofed tier would have sent the sticker as a sticker, which Discord refuses.
        let both = plugins(true, true);
        assert_eq!(send_sticker(&both, upsell_tier(&both, None)), None);
    }

    #[test]
    fn a_pack_or_own_server_sticker_is_never_faked() {
        let mut sticker = far_sticker();
        assert!(!sticker_needs_link(None, &sticker, Some(20), || false));
        sticker.pack_id = Some(1);
        assert!(!sticker_needs_link(None, &sticker, Some(10), || false));
        sticker.pack_id = None;
        sticker.available = false;
        assert!(sticker_needs_link(Some(2), &sticker, Some(20), || true));
    }

    const WAVE_LINK: &str =
        "https://cdn.discordapp.com/emojis/1.webp?size=48&name=wave&lossless=true";

    fn message_with(content: &str) -> Message {
        Message::from_value(&serde_json::json!({
            "id": "1",
            "channel_id": "2",
            "content": content,
            "timestamp": "2026-12-10T00:00:00+00:00",
            "author": { "id": "3", "username": "a" }
        }))
        .expect("a message")
    }

    fn receive(compound: bool) -> Option<ReceiveSettings> {
        Some(ReceiveSettings {
            emojis: true,
            stickers: true,
            compound,
        })
    }

    #[test]
    fn an_emoji_link_becomes_the_emoji_and_nothing_changes_while_the_plugin_is_off() {
        let stores = Stores::default();
        let message = message_with(WAVE_LINK);
        let blocks = parse(&message.content);
        // The plugin off: no settings, so the blocks come back as they were.
        assert_eq!(
            transform_blocks_with(blocks.clone(), &message, &stores, None),
            blocks
        );
        let drawn = transform_blocks_with(blocks, &message, &stores, receive(false));
        let [Block::Paragraph(spans)] = drawn.as_slice() else {
            panic!("one paragraph");
        };
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].text, ":wave:");
        assert!(matches!(
            spans[0].kind,
            Kind::Emoji {
                id: 1,
                animated: false,
                ..
            }
        ));
    }

    #[test]
    fn a_message_of_several_parts_is_left_alone_without_the_compound_rule() {
        let stores = Stores::default();
        let message = message_with(&format!("{WAVE_LINK} hi"));
        let blocks = parse(&message.content);
        assert_eq!(
            transform_blocks_with(blocks.clone(), &message, &stores, receive(false)),
            blocks
        );
    }

    #[test]
    fn the_embed_of_a_link_drawn_as_a_fake_emoji_is_ignored() {
        let stores = Stores::default();
        let message = message_with(WAVE_LINK);
        let emoji = Embed::from_value(&serde_json::json!({"type": "image", "url": WAVE_LINK}));
        assert!(should_ignore_embed_with(
            &emoji,
            &message,
            &stores,
            receive(false).expect("settings")
        ));
        // A plain picture link is not FakeNitro's to hide.
        let picture = Embed::from_value(&serde_json::json!({
            "type": "image",
            "url": "https://cdn.discordapp.com/attachments/1/2/3.png"
        }));
        assert!(!should_ignore_embed_with(
            &picture,
            &message,
            &stores,
            receive(false).expect("settings")
        ));
    }
}
