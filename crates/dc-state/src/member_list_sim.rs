//! A stand-in for the gateway's member list replies, for replay tests and the capture harness. It answers op 37
//! sends of one guild the way the replies come in: per channel, a range that joins the channel's subscription is sent
//! with SYNC, and a range that leaves it (or the whole channel) is dropped with INVALIDATE on the member list that
//! channel reads, whatever other channel still reads that list. An unchanged subscription is not answered. The list
//! is one "online" group of `members` members.

use crate::Id;
use crate::guild_subscriptions::Range;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// The first user id of the simulated members, far from real snowflakes of the same size.
const FIRST_USER: u64 = 9_000_000_000;

pub struct MemberListSim {
    guild: Id,
    members: u64,
    /// Each subscribed channel's ranges, as last sent.
    channels: HashMap<Id, Vec<Range>>,
}

impl MemberListSim {
    pub fn new(guild: Id, members: u64) -> Self {
        Self {
            guild,
            members,
            channels: HashMap::new(),
        }
    }

    pub fn guild(&self) -> Id {
        self.guild
    }

    /// Row `index` of the list: the group header, then the members.
    fn item(index: u64) -> Value {
        if index == 0 {
            return json!({"group": {"id": "online"}});
        }
        json!({"member": {
            "user": {"id": (FIRST_USER + index).to_string(), "username": format!("member{index}"), "discriminator": "0"},
            "roles": [],
            "presence": {"status": "online"},
        }})
    }

    fn update(&self, list: &str, ops: Vec<Value>) -> Value {
        json!({
            "guild_id": self.guild.to_string(),
            "id": list,
            "member_count": self.members,
            "online_count": self.members,
            "groups": [{"id": "online", "count": self.members}],
            "ops": ops,
        })
    }

    fn sync(&self, [start, end]: Range) -> Value {
        let items: Vec<Value> = (start..=end.min(self.members)).map(Self::item).collect();
        json!({"op": "SYNC", "range": [start, end], "items": items})
    }

    /// The `GUILD_MEMBER_LIST_UPDATE`s that answer one op 37 send (guild id to subscription), one per list, in the
    /// order their first operation came. `list_of` names the member list a channel reads.
    pub fn answer(
        &mut self,
        subscriptions: &Map<String, Value>,
        list_of: impl Fn(Id) -> String,
    ) -> Vec<Value> {
        let Some(channels) = subscriptions
            .get(&self.guild.to_string())
            .and_then(|subscription| subscription.get("channels"))
            .and_then(Value::as_object)
        else {
            return Vec::new();
        };
        let next: HashMap<Id, Vec<Range>> = channels
            .iter()
            .filter_map(|(channel, ranges)| {
                Some((
                    channel.parse().ok()?,
                    serde_json::from_value(ranges.clone()).ok()?,
                ))
            })
            .collect();
        let mut lists: Vec<(String, Vec<Value>)> = Vec::new();
        let mut push = |list: String, op: Value| match lists.iter_mut().find(|(id, _)| *id == list)
        {
            Some((_, ops)) => ops.push(op),
            None => lists.push((list, vec![op])),
        };
        let mut gone: Vec<(&Id, &Vec<Range>)> = self.channels.iter().collect();
        gone.sort_unstable();
        for (channel, ranges) in gone {
            let kept = next.get(channel);
            for range in ranges {
                if !kept.is_some_and(|kept| kept.contains(range)) {
                    push(
                        list_of(*channel),
                        json!({"op": "INVALIDATE", "range": range}),
                    );
                }
            }
        }
        let mut joined: Vec<(&Id, &Vec<Range>)> = next.iter().collect();
        joined.sort_unstable();
        for (channel, ranges) in joined {
            let had = self.channels.get(channel);
            for range in ranges {
                if !had.is_some_and(|had| had.contains(range)) {
                    push(list_of(*channel), self.sync(*range));
                }
            }
        }
        self.channels = next;
        lists
            .into_iter()
            .map(|(list, ops)| self.update(&list, ops))
            .collect()
    }

    /// A presence change of the first member: an UPDATE of its row on every list a subscribed channel reads.
    pub fn presence_change(&self, list_of: impl Fn(Id) -> String) -> Vec<Value> {
        let mut lists: Vec<String> = self
            .channels
            .keys()
            .map(|channel| list_of(*channel))
            .collect();
        lists.sort_unstable();
        lists.dedup();
        lists
            .iter()
            .map(|list| {
                self.update(
                    list,
                    vec![json!({"op": "UPDATE", "index": 1, "item": Self::item(1)})],
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_ranges_are_synced_and_dropped_ones_invalidated_per_channel() {
        let mut sim = MemberListSim::new(1, 250);
        let list_of = |channel: Id| {
            if channel == 12 {
                "7".to_owned()
            } else {
                "everyone".to_owned()
            }
        };
        let send = |channels: Value| {
            let mut subscriptions = Map::new();
            subscriptions.insert("1".into(), json!({ "channels": channels }));
            subscriptions
        };
        let ops = |updates: &[Value]| -> Vec<(String, String, Value)> {
            updates
                .iter()
                .flat_map(|update| {
                    update["ops"].as_array().unwrap().iter().map(|op| {
                        (
                            update["id"].as_str().unwrap().to_owned(),
                            op["op"].as_str().unwrap().to_owned(),
                            op["range"].clone(),
                        )
                    })
                })
                .collect()
        };
        let first = sim.answer(&send(json!({"10": [[0, 99]]})), list_of);
        assert_eq!(
            ops(&first),
            [("everyone".into(), "SYNC".into(), json!([0, 99]))]
        );
        assert_eq!(first[0]["ops"][0]["items"].as_array().unwrap().len(), 100);
        // The same subscription again: no answer.
        assert!(
            sim.answer(&send(json!({"10": [[0, 99]]})), list_of)
                .is_empty()
        );
        // A sibling of the same list, then a scroll: only what changed.
        sim.answer(&send(json!({"10": [[0, 99]], "11": [[0, 99]]})), list_of);
        let scrolled = sim.answer(
            &send(json!({"10": [[0, 99], [200, 299]], "11": [[0, 99]]})),
            list_of,
        );
        assert_eq!(
            ops(&scrolled),
            [("everyone".into(), "SYNC".into(), json!([200, 299]))]
        );
        // The last range stops at the list's end.
        assert_eq!(scrolled[0]["ops"][0]["items"].as_array().unwrap().len(), 51);
        // The sibling dropped: its range is invalidated on the shared list.
        let dropped = sim.answer(&send(json!({"10": [[0, 99], [200, 299]]})), list_of);
        assert_eq!(
            ops(&dropped),
            [("everyone".into(), "INVALIDATE".into(), json!([0, 99]))]
        );
        // Another guild's send is not this guild's.
        let mut other = Map::new();
        other.insert("2".into(), json!({"channels": {"12": [[0, 99]]}}));
        assert!(sim.answer(&other, list_of).is_empty());
    }
}
