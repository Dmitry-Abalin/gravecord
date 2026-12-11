//! What Create and Add in the group DM picker send, as module 753190 does it (`createNewDM`, `pushToExistingDM`)
//! through module 308528:
//!
//! - With more than one person picked, a friend (or anyone, between two staff accounts) joins the group and everyone
//!   else is sent an invite link instead (`te`, `e4`): a group cannot be made with people who are not friends.
//! - A new group: `POST /users/@me/channels {recipients}`, or, with link-only people and one friend,
//!   `POST /users/@me/channels/group-dm-shell {recipient_id}` (`tt`); both with the context `New Group DM`. One person
//!   picked opens the DM with them, the open one when there is one.
//! - An open group: each friend goes in with `PUT /channels/{id}/recipients/{user}` (context `Add Friends to DM`), the
//!   first one alone, then the rest (`addRecipients`).
//! - An open 1:1 DM: its partner is split as well (`_promoteDMToGroupDM`); a friend partner with friends picked takes
//!   the `PUT` path on the DM, whose first answer is the new group the rest go to; otherwise a new group is made.
//! - The link-only people, bots left out (`ey`): `POST /channels/{id}/invites {max_age: 86400}` (context
//!   `Group DM Invite Create`), then, one person at a time (module 774300's queue), their DM
//!   (`ensurePrivateChannel`) and the link sent in it (`sendInvite`). A toast names who got it, or who did not.
//! - A refused create shows "An error occurred, please try again." (`tn`); a quarantined account also gets the
//!   limited access modal. A captcha opens the captcha modal and the same request goes again with the solved token;
//!   closing the modal unsolved is a refusal. A refused `PUT` is only announced to screen readers (`addRecipient`).

use super::Root;
use super::rest_captcha::{CaptchaContext, PendingRestRequest};
use crate::net::Request;
use dc_auth::CaptchaChallenge;
use dc_state::Id;
use gpui::Context;
use serde_json::{Value, json};
use std::collections::VecDeque;

/// The `location` each request sends in its context.
pub(super) mod location {
    /// `createNewDM` and `_promoteDMToGroupDM`.
    pub const NEW_GROUP_DM: &str = "New Group DM";
    /// `ThZ.ADD_FRIENDS_TO_DM` of module 652215.
    pub const ADD_FRIENDS_TO_DM: &str = "Add Friends to DM";
    /// `PE1.GROUP_DM` of module 652215.
    pub const GROUP_DM_INVITE: &str = "Group DM Invite Create";
}

/// `inviteMaxAgeSeconds` of `2026-02-longer-group-dm-invites` in its default and control variation.
const INVITE_MAX_AGE: u64 = 86_400;
/// `t02.QUARANTINED` of module 652215: `openPrivateChannel` opens the limited access modal for it.
const QUARANTINED: u64 = 20_026;
/// Every key of this file starts so.
pub(super) const KEY_PREFIX: &str = "group-dm-flow:";
const CREATE_KEY: &str = "group-dm-flow:create";

fn add_key(channel: Id, user: Id) -> String {
    format!("{KEY_PREFIX}add:{channel}:{user}")
}

fn invite_key(channel: Id) -> String {
    format!("{KEY_PREFIX}invite:{channel}")
}

fn invite_dm_key(channel: Id, user: Id) -> String {
    format!("{KEY_PREFIX}invite-dm:{channel}:{user}")
}

/// What the picker is open on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    /// New Message.
    New,
    /// Invite to Group DM.
    Group(Id),
    /// Add to DM, with the DM's other person.
    Dm { channel: Id, partner: Id },
}

/// The create request of `tt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Create {
    /// `openPrivateChannel`: `POST /users/@me/channels {recipients}`.
    Channels(Vec<Id>),
    /// `createGroupDmShell`: `POST /users/@me/channels/group-dm-shell {recipient_id}`.
    Shell(Id),
}

/// What Create does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// The open DM with the one person picked (`_openCachedDMChannel`).
    Open(Id),
    /// A new DM or group, then invites to it.
    Create { create: Create, invite: Vec<Id> },
    /// Friends put in `channel` one by one, then invites to where they went.
    Add {
        channel: Id,
        users: Vec<Id>,
        invite: Vec<Id>,
    },
    /// Invites to `channel` only.
    Invite { channel: Id, invite: Vec<Id> },
}

/// `te`: the people who join (`e4`: friends, or anyone when both accounts are staff) and the ones sent a link.
pub(super) fn split(users: &[Id], joins: impl Fn(Id) -> bool) -> (Vec<Id>, Vec<Id>) {
    users.iter().partition(|user| joins(**user))
}

/// `tt`: the shell when link-only people come along with one friend, else the recipients.
fn create(recipients: Vec<Id>, link_only: bool) -> Create {
    if link_only && recipients.len() == 1 {
        Create::Shell(recipients[0])
    } else {
        Create::Channels(recipients)
    }
}

/// `handleInviteUsers` without the duplicate group confirmation: what Create does with `picked` on `target`.
pub(super) fn plan(
    target: Target,
    picked: &[Id],
    joins: impl Fn(Id) -> bool,
    open_dm: impl Fn(Id) -> Option<Id>,
) -> Plan {
    // `openPrivateChannel` with one recipient opens the cached DM first.
    let new = |create: Create, invite: Vec<Id>| match &create {
        Create::Channels(recipients) if recipients.len() == 1 => match open_dm(recipients[0]) {
            Some(channel) => Plan::Open(channel),
            None => Plan::Create { create, invite },
        },
        _ => Plan::Create { create, invite },
    };
    match target {
        Target::New if picked.len() == 1 => new(Create::Channels(picked.to_vec()), Vec::new()),
        Target::New => {
            let (recipients, invite) = split(picked, joins);
            let link_only = !invite.is_empty();
            new(create(recipients, link_only), invite)
        }
        Target::Group(channel) => {
            let (users, invite) = split(picked, joins);
            if users.is_empty() {
                Plan::Invite { channel, invite }
            } else {
                Plan::Add {
                    channel,
                    users,
                    invite,
                }
            }
        }
        Target::Dm { channel, partner } => {
            let (friends, mut others) = split(picked, &joins);
            let friend = joins(partner);
            let mut recipients = friends.clone();
            if friend {
                recipients.push(partner);
            } else {
                others.push(partner);
            }
            if friend && !friends.is_empty() {
                Plan::Add {
                    channel,
                    users: friends,
                    invite: others,
                }
            } else if !recipients.is_empty() || !others.is_empty() {
                let link_only = !others.is_empty();
                new(create(recipients, link_only), others)
            } else {
                Plan::Invite {
                    channel,
                    invite: Vec::new(),
                }
            }
        }
    }
}

fn context(location: &str) -> Value {
    json!({ "location": location })
}

/// The create's request with its context.
pub(super) fn create_request(create: &Create) -> Request {
    let (route, body) = match create {
        Create::Channels(recipients) => {
            let ids: Vec<String> = recipients.iter().map(Id::to_string).collect();
            ("/users/@me/channels", json!({ "recipients": ids }))
        }
        Create::Shell(friend) => (
            "/users/@me/channels/group-dm-shell",
            json!({ "recipient_id": friend.to_string() }),
        ),
    };
    Request::RestWithContext {
        key: Some(CREATE_KEY.to_owned()),
        method: reqwest::Method::POST,
        route: route.to_owned(),
        body: Some(body),
        context: context(location::NEW_GROUP_DM),
    }
}

/// `addRecipient`: a `PUT` with no body.
pub(super) fn add_request(channel: Id, user: Id) -> Request {
    Request::RestWithContext {
        key: Some(add_key(channel, user)),
        method: reqwest::Method::PUT,
        route: format!("/channels/{channel}/recipients/{user}"),
        body: None,
        context: context(location::ADD_FRIENDS_TO_DM),
    }
}

/// `createInvite(channel, {max_age}, "Group DM Invite Create")`.
pub(super) fn invite_request(channel: Id) -> Request {
    Request::RestWithContext {
        key: Some(invite_key(channel)),
        method: reqwest::Method::POST,
        route: format!("/channels/{channel}/invites"),
        body: Some(json!({ "max_age": INVITE_MAX_AGE })),
        context: context(location::GROUP_DM_INVITE),
    }
}

/// `ensurePrivateChannel(user)`: the DM the link goes to, with no context.
pub(super) fn invite_dm_request(channel: Id, user: Id) -> Request {
    Request::Rest {
        key: Some(invite_dm_key(channel, user)),
        method: reqwest::Method::POST,
        route: "/users/@me/channels".to_owned(),
        body: Some(json!({ "recipients": [user.to_string()] })),
    }
}

/// What an answer says.
#[derive(Debug)]
pub(super) enum Answer {
    Done(Value),
    Captcha(CaptchaChallenge, bool),
    Failed { quarantined: bool },
}

/// Reads `Request::Rest`'s envelope.
pub(super) fn answer(report: &Value) -> Answer {
    if report["ok"] == true {
        return Answer::Done(report["body"].clone());
    }
    if let Some((challenge, invalid)) = super::rest_captcha::parse_captcha_response(report) {
        return Answer::Captcha(challenge, invalid);
    }
    Answer::Failed {
        quarantined: report["body"]["code"].as_u64() == Some(QUARANTINED),
    }
}

fn channel_id(body: &Value) -> Option<Id> {
    body["id"].as_str().and_then(|id| id.parse().ok())
}

/// `wWp/+6` or `gztrTs`: who the links did not reach, or who they all reached.
pub(super) fn invites_toast(names: &[String], sent: bool) -> String {
    let key = if sent { "gztrTs" } else { "wWp/+6" };
    let count = names.len();
    dc_intl::format(
        key,
        &[
            ("inviteCount", count.into()),
            ("username1", names[0].as_str().into()),
            (
                "username2",
                names.get(1).map(String::as_str).unwrap_or_default().into(),
            ),
            ("remaining", count.saturating_sub(2).into()),
        ],
    )
}

/// Friends going into a group by `PUT`.
#[derive(Debug)]
struct Adding {
    /// The group, or the 1:1 DM the first `PUT` turns into a group.
    channel: Id,
    /// Who goes in after the first one.
    rest: Vec<Id>,
    /// The keys still waiting.
    waiting: Vec<String>,
    /// Whether the first answer came.
    first_done: bool,
    invite: Vec<Id>,
}

/// One person a link goes to, and where it stands.
#[derive(Debug)]
enum Stage {
    Dm(Id),
    Message(Id, String),
}

/// The links of one group on their way (module 774300's queue: one person at a time).
#[derive(Debug)]
struct Batch {
    channel: Id,
    link: String,
    queue: VecDeque<Id>,
    current: Option<Stage>,
    sent: Vec<String>,
    failed: Vec<String>,
}

/// The requests of this file waiting for their answers.
#[derive(Debug, Default)]
pub(crate) struct Flow {
    /// The create on its way and the people its group invites.
    create: Option<(Create, Vec<Id>)>,
    adds: Vec<Adding>,
    /// Invite links being made: the group and who they go to.
    invites: Vec<(Id, Vec<Id>)>,
    batches: Vec<Batch>,
    /// A critical toast to show at the next frame, from a place without a context (a captcha closed unsolved).
    toast: Option<String>,
    /// Capture only: the requests are written here instead of sent, and the answers come from the script.
    #[cfg(feature = "capture")]
    script: Option<Vec<String>>,
}

impl Root {
    /// Sends one request of this file.
    fn group_dm_send(&mut self, request: Request) {
        #[cfg(feature = "capture")]
        if let Some(log) = self.group_dm_flow.script.as_mut() {
            log.push(describe(&request));
            return;
        }
        let _ = self.requests.send(request);
    }

    /// Sends the invite link in the DM; the message's nonce, which its end is reported by.
    fn group_dm_send_link(&mut self, dm: Id, link: String) -> Option<String> {
        #[cfg(feature = "capture")]
        if let Some(log) = self.group_dm_flow.script.as_mut() {
            log.push(format!("message {dm} {link}"));
            return Some(format!("script-{dm}"));
        }
        self.start_local_text_nonce(dm, link)
    }

    /// `e4`: a friend, or anyone when both accounts are staff.
    fn group_dm_joins(&self, user: Id) -> bool {
        if self.stores.relationships.get(&user) == Some(&super::friends::RELATIONSHIP_FRIEND) {
            return true;
        }
        let staff = |user: Option<&dc_state::User>| {
            user.is_some_and(|user| user.has_flag(dc_state::USER_FLAG_STAFF))
        };
        staff(self.stores.current_user.as_ref()) && staff(self.stores.users.get(&user))
    }

    /// The open 1:1 DM with `user`.
    fn group_dm_open_dm(&self, user: Id) -> Option<Id> {
        self.stores
            .private_channels
            .iter()
            .find(|channel| channel.kind == 1 && channel.recipients == [user])
            .map(|channel| channel.id)
    }

    /// What the picker is open on.
    pub(super) fn group_dm_target(&self, channel: Option<Id>) -> Target {
        let Some(channel) = channel else {
            return Target::New;
        };
        match self
            .stores
            .private_channels
            .iter()
            .find(|known| known.id == channel)
        {
            Some(known) if known.kind == 1 && known.recipients.len() == 1 => Target::Dm {
                channel,
                partner: known.recipients[0],
            },
            _ => Target::Group(channel),
        }
    }

    /// Create with `picked` on `target`.
    pub(super) fn group_dm_run(&mut self, target: Target, picked: &[Id], cx: &mut Context<Self>) {
        let plan = plan(
            target,
            picked,
            |user| self.group_dm_joins(user),
            |user| self.group_dm_open_dm(user),
        );
        match plan {
            Plan::Open(channel) => self.select_home(Some(channel)),
            Plan::Create { create, invite } => {
                self.group_dm_send(create_request(&create));
                self.group_dm_flow.create = Some((create, invite));
            }
            Plan::Add {
                channel,
                users,
                invite,
            } => {
                let first = users[0];
                let key = add_key(channel, first);
                self.group_dm_flow.adds.push(Adding {
                    channel,
                    rest: users[1..].to_vec(),
                    waiting: vec![key],
                    first_done: false,
                    invite,
                });
                self.group_dm_send(add_request(channel, first));
            }
            Plan::Invite { channel, invite } => self.group_dm_invite(channel, invite),
        }
        cx.notify();
    }

    /// The answer to a request of this file; true when `key` was one.
    pub(super) fn group_dm_flow_answered(
        &mut self,
        key: &str,
        report: &Value,
        cx: &mut Context<Self>,
    ) -> bool {
        if !key.starts_with(KEY_PREFIX) {
            return false;
        }
        if key == CREATE_KEY {
            self.group_dm_create_answered(report, cx);
        } else if let Some(rest) = key.strip_prefix(&format!("{KEY_PREFIX}add:")) {
            self.group_dm_add_answered(key, rest, report);
        } else if let Some(rest) = key.strip_prefix(&format!("{KEY_PREFIX}invite:")) {
            if let Ok(channel) = rest.parse::<Id>() {
                self.group_dm_invite_answered(channel, report, cx);
            }
        } else if let Some(rest) = key.strip_prefix(&format!("{KEY_PREFIX}invite-dm:")) {
            let mut parts = rest.split(':').filter_map(|part| part.parse::<Id>().ok());
            if let (Some(channel), Some(user)) = (parts.next(), parts.next()) {
                self.group_dm_invite_dm_answered(channel, user, report, cx);
            }
        }
        cx.notify();
        true
    }

    fn group_dm_create_answered(&mut self, report: &Value, cx: &mut Context<Self>) {
        let Some((create, invite)) = self.group_dm_flow.create.clone() else {
            return;
        };
        match answer(report) {
            Answer::Captcha(challenge, invalid) => {
                let Request::RestWithContext {
                    method,
                    route,
                    body,
                    context,
                    ..
                } = create_request(&create)
                else {
                    return;
                };
                self.open_rest_captcha(
                    challenge,
                    PendingRestRequest {
                        key: CREATE_KEY.to_owned(),
                        method,
                        route,
                        body,
                        rest_context: Some(context),
                        context: CaptchaContext::GroupDm {
                            key: CREATE_KEY.to_owned(),
                        },
                    },
                    super::rest_captcha::invalid_retry_note(invalid),
                    cx,
                );
            }
            Answer::Done(body) => {
                self.group_dm_flow.create = None;
                self.stores.add_private_channel(&body);
                if let Some(channel) = channel_id(&body) {
                    self.select_home(Some(channel));
                    self.group_dm_invite(channel, invite);
                }
            }
            Answer::Failed { quarantined } => {
                self.group_dm_flow.create = None;
                if quarantined {
                    self.limited_access_alert(cx);
                }
                self.put_critical_toast(dc_intl::t("fEptJP").to_owned(), cx);
            }
        }
    }

    /// The captcha of `key` closed unsolved: the create was refused.
    pub(super) fn group_dm_flow_cancelled(&mut self, key: &str) {
        if key == CREATE_KEY && self.group_dm_flow.create.take().is_some() {
            self.group_dm_flow.toast = Some(dc_intl::t("fEptJP").to_owned());
        }
    }

    /// Shows the toast a place without a context left.
    pub(super) fn group_dm_flow_toast(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.group_dm_flow.toast.take() {
            self.put_critical_toast(text, cx);
        }
    }

    /// A `PUT` answered. The first one's answer on a 1:1 DM is the new group, where the rest go; a refusal stays
    /// where it was (`addRecipient` catches it).
    fn group_dm_add_answered(&mut self, key: &str, rest: &str, report: &Value) {
        let Some(at) = self
            .group_dm_flow
            .adds
            .iter()
            .position(|adding| adding.waiting.iter().any(|waiting| waiting == key))
        else {
            return;
        };
        let channel = rest.split(':').next().and_then(|id| id.parse::<Id>().ok());
        let mut send = Vec::new();
        {
            let adding = &mut self.group_dm_flow.adds[at];
            adding.waiting.retain(|waiting| waiting != key);
            if !adding.first_done && channel == Some(adding.channel) {
                adding.first_done = true;
                // `201 === status`: the answer is a channel, the group the DM became.
                let body = &report["body"];
                if report["ok"] == true
                    && let Some(group) = channel_id(body).filter(|id| *id != adding.channel)
                {
                    adding.channel = group;
                    send.push(None);
                }
                let target = adding.channel;
                for user in std::mem::take(&mut adding.rest) {
                    adding.waiting.push(add_key(target, user));
                    send.push(Some((target, user)));
                }
            }
        }
        if send.first() == Some(&None) {
            self.stores.add_private_channel(&report["body"]);
            let group = self.group_dm_flow.adds[at].channel;
            self.select_home(Some(group));
        }
        for (target, user) in send.into_iter().flatten() {
            self.group_dm_send(add_request(target, user));
        }
        let adding = &self.group_dm_flow.adds[at];
        if adding.first_done && adding.waiting.is_empty() {
            let adding = self.group_dm_flow.adds.remove(at);
            self.group_dm_invite(adding.channel, adding.invite);
        }
    }

    /// `ey`: the invite link for the people who could not join, bots and unknown people left out.
    fn group_dm_invite(&mut self, channel: Id, users: Vec<Id>) {
        let users: Vec<Id> = users
            .into_iter()
            .filter(|user| self.stores.users.get(user).is_some_and(|user| !user.bot))
            .collect();
        if users.is_empty() {
            return;
        }
        self.group_dm_flow.invites.push((channel, users));
        self.group_dm_send(invite_request(channel));
    }

    fn group_dm_invite_answered(&mut self, channel: Id, report: &Value, cx: &mut Context<Self>) {
        let Some(at) = self
            .group_dm_flow
            .invites
            .iter()
            .position(|(known, _)| *known == channel)
        else {
            return;
        };
        let (_, users) = self.group_dm_flow.invites.remove(at);
        let code = (report["ok"] == true)
            .then(|| report["body"]["code"].as_str())
            .flatten();
        let Some(code) = code else {
            self.put_critical_toast(dc_intl::t("iRntUl").to_owned(), cx);
            return;
        };
        self.invite_codes.insert(channel, code.to_owned());
        self.group_dm_flow.batches.push(Batch {
            channel,
            link: format!("https://discord.gg/{code}"),
            queue: users.into(),
            current: None,
            sent: Vec::new(),
            failed: Vec::new(),
        });
        self.group_dm_pump(channel, cx);
    }

    /// The next person of the batch, or its toast when everyone had their turn.
    fn group_dm_pump(&mut self, channel: Id, cx: &mut Context<Self>) {
        let Some(at) = self
            .group_dm_flow
            .batches
            .iter()
            .position(|batch| batch.channel == channel)
        else {
            return;
        };
        let batch = &mut self.group_dm_flow.batches[at];
        if batch.current.is_some() {
            return;
        }
        if let Some(user) = batch.queue.pop_front() {
            batch.current = Some(Stage::Dm(user));
            self.group_dm_send(invite_dm_request(channel, user));
            return;
        }
        let batch = self.group_dm_flow.batches.remove(at);
        if !batch.failed.is_empty() {
            self.put_critical_toast(invites_toast(&batch.failed, false), cx);
        } else if !batch.sent.is_empty() {
            self.put_app_toast(invites_toast(&batch.sent, true), true, cx);
        }
    }

    /// The person's name in the toast (`getName`).
    fn group_dm_name(&self, user: Id) -> String {
        self.stores
            .users
            .get(&user)
            .map(|user| user.display_name().to_owned())
            .unwrap_or_default()
    }

    /// The person's turn ended.
    fn group_dm_turn_ended(&mut self, at: usize, user: Id, sent: bool, cx: &mut Context<Self>) {
        let name = self.group_dm_name(user);
        let batch = &mut self.group_dm_flow.batches[at];
        batch.current = None;
        if sent {
            batch.sent.push(name);
        } else {
            batch.failed.push(name);
        }
        let channel = batch.channel;
        self.group_dm_pump(channel, cx);
    }

    fn group_dm_invite_dm_answered(
        &mut self,
        channel: Id,
        user: Id,
        report: &Value,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.group_dm_flow.batches.iter().position(|batch| {
            batch.channel == channel
                && matches!(batch.current, Some(Stage::Dm(waiting)) if waiting == user)
        }) else {
            return;
        };
        let dm = (report["ok"] == true)
            .then(|| channel_id(&report["body"]))
            .flatten();
        let Some(dm) = dm else {
            self.group_dm_turn_ended(at, user, false, cx);
            return;
        };
        self.stores.add_private_channel(&report["body"]);
        let link = self.group_dm_flow.batches[at].link.clone();
        match self.group_dm_send_link(dm, link) {
            Some(nonce) => {
                self.group_dm_flow.batches[at].current = Some(Stage::Message(user, nonce));
            }
            None => self.group_dm_turn_ended(at, user, false, cx),
        }
    }

    /// A message of the send queue ended; when it was an invite link, the person's turn ends with it.
    pub(super) fn group_dm_invite_send_ended(
        &mut self,
        nonce: &str,
        sent: bool,
        cx: &mut Context<Self>,
    ) {
        let found = self
            .group_dm_flow
            .batches
            .iter()
            .enumerate()
            .find_map(|(at, batch)| match &batch.current {
                Some(Stage::Message(user, waiting)) if waiting == nonce => Some((at, *user)),
                _ => None,
            });
        if let Some((at, user)) = found {
            self.group_dm_turn_ended(at, user, sent, cx);
        }
    }
}

/// A request as one line: method, route, context and body.
#[cfg(any(test, feature = "capture"))]
fn describe(request: &Request) -> String {
    match request {
        Request::RestWithContext {
            method,
            route,
            body,
            context,
            ..
        } => format!(
            "{method} {route} context={context} body={}",
            body.clone().unwrap_or(Value::Null)
        ),
        Request::Rest {
            method,
            route,
            body,
            ..
        } => format!(
            "{method} {route} body={}",
            body.clone().unwrap_or(Value::Null)
        ),
        _ => "other".to_owned(),
    }
}

#[cfg(feature = "capture")]
impl Root {
    /// `group-dm-create <answer>...`: the picker's Create with what it holds, each request answered in turn with the
    /// next `<answer>` (an envelope as `net` reports one: `{"ok", "status", "body"}`) instead of the network, and the
    /// requests it made written back. Nothing is sent: links are written instead of posted, and a message counts as
    /// sent.
    pub(crate) fn script_group_dm_create(
        &mut self,
        answers: &[Value],
        cx: &mut Context<Self>,
    ) -> String {
        self.group_dm_flow.script = Some(Vec::new());
        self.group_dm_create(cx);
        let mut answers = answers.iter();
        let mut lines = Vec::new();
        loop {
            let log = self.group_dm_flow.script.as_mut().map(std::mem::take);
            let log = log.unwrap_or_default();
            if log.is_empty() {
                break;
            }
            for line in log {
                lines.push(line.clone());
                if let Some(rest) = line.strip_prefix("message ") {
                    let dm = rest.split(' ').next().unwrap_or_default();
                    self.group_dm_invite_send_ended(&format!("script-{dm}"), true, cx);
                    continue;
                }
                let Some(report) = answers.next() else {
                    continue;
                };
                let key = self.group_dm_script_key(&line);
                if let Some(key) = key {
                    self.group_dm_flow_answered(&key, report, cx);
                }
            }
        }
        self.group_dm_flow.script = None;
        lines.join(" | ")
    }

    /// The key of a request written by the script.
    fn group_dm_script_key(&self, line: &str) -> Option<String> {
        let route = line.split(' ').nth(1)?;
        if route.starts_with("/users/@me/channels") && line.contains("New Group DM") {
            return Some(CREATE_KEY.to_owned());
        }
        if let Some(rest) = route.strip_prefix("/channels/") {
            let mut parts = rest.split('/');
            let channel: Id = parts.next()?.parse().ok()?;
            return match (parts.next(), parts.next()) {
                (Some("recipients"), Some(user)) => Some(add_key(channel, user.parse().ok()?)),
                (Some("invites"), None) => Some(invite_key(channel)),
                _ => None,
            };
        }
        if route == "/users/@me/channels" {
            let batch =
                self.group_dm_flow
                    .batches
                    .iter()
                    .find_map(|batch| match batch.current {
                        Some(Stage::Dm(user)) => Some((batch.channel, user)),
                        _ => None,
                    })?;
            return Some(invite_dm_key(batch.0, batch.1));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    const FRIEND_A: Id = 11;
    const FRIEND_B: Id = 12;
    const STRANGER: Id = 21;
    const STRANGER_B: Id = 22;

    fn joins(user: Id) -> bool {
        user < 20
    }

    fn no_dm(_: Id) -> Option<Id> {
        None
    }

    fn decoded(request: &Request) -> (String, String, Value, Option<Value>) {
        match request {
            Request::RestWithContext {
                method,
                route,
                body,
                context,
                ..
            } => {
                let header = dc_http::context_properties(context);
                let context: Value = serde_json::from_slice(
                    &base64::engine::general_purpose::STANDARD
                        .decode(header)
                        .unwrap(),
                )
                .unwrap();
                (
                    method.to_string(),
                    route.clone(),
                    body.clone().unwrap_or(Value::Null),
                    Some(context),
                )
            }
            Request::Rest {
                method,
                route,
                body,
                ..
            } => (
                method.to_string(),
                route.clone(),
                body.clone().unwrap_or(Value::Null),
                None,
            ),
            _ => panic!("not a REST request"),
        }
    }

    #[test]
    fn friends_make_the_group_with_its_context() {
        let plan = plan(Target::New, &[FRIEND_A, FRIEND_B], joins, no_dm);
        let Plan::Create { create, invite } = plan else {
            panic!("not a create: {plan:?}");
        };
        assert!(invite.is_empty());
        let (method, route, body, context) = decoded(&create_request(&create));
        assert_eq!(method, "POST");
        assert_eq!(route, "/users/@me/channels");
        assert_eq!(body, json!({"recipients": ["11", "12"]}));
        assert_eq!(context, Some(json!({"location": "New Group DM"})));
    }

    #[test]
    fn a_stranger_is_invited_by_link_instead_of_added() {
        // Two friends and a stranger: the friends make the group, the stranger gets the link.
        let plan_many = plan(Target::New, &[FRIEND_A, STRANGER, FRIEND_B], joins, no_dm);
        assert_eq!(
            plan_many,
            Plan::Create {
                create: Create::Channels(vec![FRIEND_A, FRIEND_B]),
                invite: vec![STRANGER],
            }
        );
        // One friend and a stranger: the group DM shell with the friend.
        let shell = plan(Target::New, &[STRANGER, FRIEND_A], joins, no_dm);
        let Plan::Create { create, invite } = shell else {
            panic!("not a create");
        };
        assert_eq!(invite, vec![STRANGER]);
        let (method, route, body, context) = decoded(&create_request(&create));
        assert_eq!(method, "POST");
        assert_eq!(route, "/users/@me/channels/group-dm-shell");
        assert_eq!(body, json!({"recipient_id": "11"}));
        assert_eq!(context, Some(json!({"location": "New Group DM"})));
        // Strangers only: an empty group, then the links.
        assert_eq!(
            plan(Target::New, &[STRANGER, STRANGER_B], joins, no_dm),
            Plan::Create {
                create: Create::Channels(Vec::new()),
                invite: vec![STRANGER, STRANGER_B],
            }
        );
    }

    #[test]
    fn one_person_opens_their_dm() {
        assert_eq!(
            plan(Target::New, &[STRANGER], joins, no_dm),
            Plan::Create {
                create: Create::Channels(vec![STRANGER]),
                invite: Vec::new(),
            }
        );
        assert_eq!(
            plan(Target::New, &[STRANGER], joins, |_| Some(99)),
            Plan::Open(99)
        );
    }

    #[test]
    fn an_open_group_takes_friends_and_links_the_rest() {
        let plan = plan(Target::Group(5), &[STRANGER, FRIEND_A], joins, no_dm);
        assert_eq!(
            plan,
            Plan::Add {
                channel: 5,
                users: vec![FRIEND_A],
                invite: vec![STRANGER],
            }
        );
        let (method, route, body, context) = decoded(&add_request(5, FRIEND_A));
        assert_eq!(method, "PUT");
        assert_eq!(route, "/channels/5/recipients/11");
        assert_eq!(body, Value::Null);
        assert_eq!(context, Some(json!({"location": "Add Friends to DM"})));
        assert_eq!(
            super::plan(Target::Group(5), &[STRANGER], joins, no_dm),
            Plan::Invite {
                channel: 5,
                invite: vec![STRANGER],
            }
        );
    }

    #[test]
    fn a_dm_with_a_friend_grows_by_put() {
        let dm = Target::Dm {
            channel: 7,
            partner: FRIEND_A,
        };
        assert_eq!(
            plan(dm, &[FRIEND_B, STRANGER], joins, no_dm),
            Plan::Add {
                channel: 7,
                users: vec![FRIEND_B],
                invite: vec![STRANGER],
            }
        );
        // Only a stranger picked: a shell with the friend, the stranger linked.
        assert_eq!(
            plan(dm, &[STRANGER], joins, no_dm),
            Plan::Create {
                create: Create::Shell(FRIEND_A),
                invite: vec![STRANGER],
            }
        );
    }

    #[test]
    fn a_dm_with_a_stranger_makes_a_new_group_and_links_them() {
        let dm = Target::Dm {
            channel: 7,
            partner: STRANGER,
        };
        assert_eq!(
            plan(dm, &[FRIEND_A, FRIEND_B], joins, no_dm),
            Plan::Create {
                create: Create::Channels(vec![FRIEND_A, FRIEND_B]),
                invite: vec![STRANGER],
            }
        );
        assert_eq!(
            plan(dm, &[FRIEND_A], joins, no_dm),
            Plan::Create {
                create: Create::Shell(FRIEND_A),
                invite: vec![STRANGER],
            }
        );
    }

    #[test]
    fn the_invite_and_its_dm_go_as_the_official_client_sends_them() {
        let (method, route, body, context) = decoded(&invite_request(5));
        assert_eq!(method, "POST");
        assert_eq!(route, "/channels/5/invites");
        assert_eq!(body, json!({"max_age": 86400}));
        assert_eq!(context, Some(json!({"location": "Group DM Invite Create"})));
        let (method, route, body, context) = decoded(&invite_dm_request(5, STRANGER));
        assert_eq!(method, "POST");
        assert_eq!(route, "/users/@me/channels");
        assert_eq!(body, json!({"recipients": ["21"]}));
        assert_eq!(context, None);
    }

    #[test]
    fn answers_read_success_captcha_and_quarantine() {
        assert!(matches!(
            answer(&json!({"ok": true, "status": 200, "body": {"id": "5"}})),
            Answer::Done(_)
        ));
        let captcha = json!({"ok": false, "status": 400, "body": {
            "captcha_key": ["captcha-required"],
            "captcha_sitekey": "sitekey",
            "captcha_service": "hcaptcha",
            "captcha_rqtoken": "rqtoken",
        }});
        assert!(matches!(answer(&captcha), Answer::Captcha(_, false)));
        assert!(matches!(
            answer(&json!({"ok": false, "status": 403, "body": {"code": 20026}})),
            Answer::Failed { quarantined: true }
        ));
        // `tn` for anything else: the refusals of a stranger, a missing access, or no answer at all.
        for report in [
            json!({"ok": false, "status": 400, "body": {"code": 50007}}),
            json!({"ok": false, "status": 403, "body": {"code": 50001}}),
            json!({"ok": false, "status": 400, "body": {"code": 40007}}),
            json!({"ok": false, "status": 0, "body": null}),
            json!({"ok": false, "status": 0, "body": null, "refused": true}),
        ] {
            assert!(matches!(
                answer(&report),
                Answer::Failed { quarantined: false }
            ));
        }
    }

    #[test]
    fn a_captcha_is_retried_with_the_same_create_and_context() {
        let Answer::Captcha(challenge, _) = answer(&json!({"ok": false, "status": 400, "body": {
            "captcha_key": ["captcha-required"],
            "captcha_sitekey": "sitekey",
            "captcha_service": "hcaptcha",
            "captcha_rqtoken": "rqtoken",
            "captcha_session_id": "session",
        }})) else {
            panic!("not a captcha");
        };
        let Request::RestWithContext {
            method,
            route,
            body,
            context,
            ..
        } = create_request(&Create::Shell(FRIEND_A))
        else {
            panic!("no context");
        };
        let pending = PendingRestRequest {
            key: CREATE_KEY.to_owned(),
            method,
            route,
            body,
            rest_context: Some(context),
            context: CaptchaContext::GroupDm {
                key: CREATE_KEY.to_owned(),
            },
        };
        let Request::RestWithCaptcha {
            key,
            route,
            body,
            captcha,
            context,
            ..
        } = super::super::rest_captcha::retry_request(challenge, pending, "SOLVED".to_owned())
        else {
            panic!("not a captcha retry");
        };
        assert_eq!(key.as_deref(), Some(CREATE_KEY));
        assert_eq!(route, "/users/@me/channels/group-dm-shell");
        assert_eq!(body, Some(json!({"recipient_id": "11"})));
        assert_eq!(context, Some(json!({"location": "New Group DM"})));
        assert_eq!(captcha.key, "SOLVED");
        assert_eq!(captcha.session_id.as_deref(), Some("session"));
    }

    #[test]
    fn the_toast_names_who_the_links_reached_or_missed() {
        let names = |list: &[&str]| {
            list.iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            invites_toast(&names(&["Wump"]), true),
            "Invite sent to Wump"
        );
        assert_eq!(
            invites_toast(&names(&["Wump", "Nelly"]), false),
            "Couldn't send invites to Wump and Nelly"
        );
        assert_eq!(
            invites_toast(&names(&["A", "B", "C", "D"]), true),
            "Invite sent to A, B, and 2 others"
        );
        assert_eq!(
            invites_toast(&names(&["A"]), false),
            "Couldn't send an invite to A"
        );
        assert_eq!(
            dc_intl::t("iRntUl"),
            "Couldn't send invites, please try again."
        );
        assert_eq!(dc_intl::t("fEptJP"), "An error occurred, please try again.");
    }

    #[test]
    fn requests_describe_themselves_for_the_script() {
        assert_eq!(
            describe(&create_request(&Create::Channels(vec![FRIEND_A]))),
            r#"POST /users/@me/channels context={"location":"New Group DM"} body={"recipients":["11"]}"#
        );
    }
}
