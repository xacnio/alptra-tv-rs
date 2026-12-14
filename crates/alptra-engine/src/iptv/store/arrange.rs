//! How the user arranged things: lists of their own, the mixed list, groups and the IPTV list's order.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{named_params, Transaction};

use super::super::models::{CustomList, IptvChannel, IptvGroup, IptvMove, IptvPlace};
use super::channels::ORDERED_CHANNELS;
use super::{events, text, IptvStore};

impl IptvStore {
    // --- lists of one's own ---

    pub fn custom_lists(&self) -> Result<Vec<CustomList>> {
        let mut statement = self.connection.prepare(
            "SELECT l.id, l.name, (SELECT COUNT(*) FROM custom_list_item i WHERE i.list_id = l.id)
             FROM custom_list l
             ORDER BY l.position, l.id",
        )?;
        let rows = statement
            .query_map([], |row| Ok(CustomList { id: row.get(0)?, name: text(row, 1)?, count: row.get(2)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Makes a list, after the others, and returns its id.
    pub fn add_custom_list(&self, name: &str) -> Result<i64> {
        self.connection.execute(
            "INSERT INTO custom_list (name, position)
             VALUES ($name, COALESCE((SELECT MAX(position) FROM custom_list), 0) + 1)",
            named_params! {"$name": name.trim()},
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    pub fn rename_custom_list(&self, id: i64, name: &str) -> Result<()> {
        self.connection.execute(
            "UPDATE custom_list SET name = $name WHERE id = $id",
            named_params! {"$name": name.trim(), "$id": id},
        )?;
        Ok(())
    }

    pub fn delete_custom_list(&self, id: i64) -> Result<()> {
        let transaction = self.begin()?;
        transaction.execute("DELETE FROM custom_list_item WHERE list_id = $id", named_params! {"$id": id})?;
        transaction.execute("DELETE FROM custom_list WHERE id = $id", named_params! {"$id": id})?;
        transaction.commit()?;
        Ok(())
    }

    /// A list's channel keys, in its order.
    pub fn custom_list_items(&self, id: i64) -> Result<Vec<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT channel_key FROM custom_list_item WHERE list_id = $id ORDER BY position")?;
        let rows = statement.query_map(named_params! {"$id": id}, |row| text(row, 0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every channel's lists, by channel key: list id to the channel's number in that list.
    pub fn custom_list_memberships(&self) -> Result<HashMap<String, HashMap<i64, i32>>> {
        let mut statement = self.connection.prepare(
            "SELECT channel_key, list_id, ROW_NUMBER() OVER (PARTITION BY list_id ORDER BY position)
             FROM custom_list_item",
        )?;
        let mut rows = statement.query([])?;
        let mut memberships: HashMap<String, HashMap<i64, i32>> = HashMap::new();
        while let Some(row) = rows.next()? {
            memberships.entry(text(row, 0)?).or_default().insert(row.get(1)?, row.get(2)?);
        }
        Ok(memberships)
    }

    /// The lists a channel is in.
    pub fn lists_holding(&self, channel_key: &str) -> Result<HashSet<i64>> {
        let mut statement = self.connection.prepare("SELECT list_id FROM custom_list_item WHERE channel_key = $key")?;
        let rows = statement.query_map(named_params! {"$key": channel_key}, |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Adds channels at the end of a list, in the order given; one already in it stays where it is.
    /// Returns how many were added.
    pub fn add_to_custom_list<S: AsRef<str>>(&self, id: i64, keys: &[S]) -> Result<usize> {
        let mut present: HashSet<String> = self.custom_list_items(id)?.into_iter().collect();
        let mut next = present.len() as i64;
        let mut added = 0;

        let transaction = self.begin()?;
        for key in keys {
            let key = key.as_ref();
            if !present.insert(key.to_owned()) {
                continue;
            }
            next += 1;
            transaction.execute(
                "INSERT INTO custom_list_item (list_id, channel_key, position) VALUES ($id, $key, $position)",
                named_params! {"$id": id, "$key": key, "$position": next},
            )?;
            added += 1;
        }
        transaction.commit()?;
        Ok(added)
    }

    /// Takes channels out of a list, the rest closing up. Returns how many were in it.
    pub fn remove_from_custom_list<S: AsRef<str>>(&self, id: i64, keys: &[S]) -> Result<usize> {
        let removing: HashSet<&str> = keys.iter().map(AsRef::as_ref).collect();
        let previous = self.custom_list_items(id)?;
        let order: Vec<String> = previous.iter().filter(|key| !removing.contains(key.as_str())).cloned().collect();

        let transaction = self.begin()?;
        for key in &removing {
            transaction.execute(
                "DELETE FROM custom_list_item WHERE list_id = $id AND channel_key = $key",
                named_params! {"$id": id, "$key": key},
            )?;
        }
        write_custom_list_order(&transaction, id, &previous, &order)?;
        transaction.commit()?;
        Ok(previous.len() - order.len())
    }

    /// Puts channels of a list together at its top or bottom, or before or after another of its channels,
    /// in the order they had in it. False when none of them is in the list.
    pub fn place_in_custom_list<S: AsRef<str>>(
        &self,
        id: i64,
        keys: &[S],
        place: IptvPlace,
        anchor: Option<&str>,
    ) -> Result<bool> {
        let order = self.custom_list_items(id)?;
        let moving: HashSet<&str> = keys.iter().map(AsRef::as_ref).collect();
        let placed: Vec<String> = order.iter().filter(|key| moving.contains(key.as_str())).cloned().collect();
        if placed.is_empty() {
            return Ok(false);
        }
        let mut rest: Vec<String> = order.iter().filter(|key| !moving.contains(key.as_str())).cloned().collect();
        let at = insertion_point(&rest, place, anchor.and_then(|anchor| rest.iter().position(|key| key == anchor)));
        rest.splice(at..at, placed);

        let transaction = self.begin()?;
        write_custom_list_order(&transaction, id, &order, &rest)?;
        transaction.commit()?;
        Ok(true)
    }

    /// Moves one channel of a list a step, or to its top or bottom. False when it cannot go that way.
    pub fn move_in_custom_list(&self, id: i64, key: &str, how: IptvMove) -> Result<bool> {
        let order = self.custom_list_items(id)?;
        let Some(at) = order.iter().position(|item| item == key) else {
            return Ok(false);
        };
        let Some(moved) = reordered(&order, at, how, |_| true) else {
            return Ok(false);
        };
        let transaction = self.begin()?;
        write_custom_list_order(&transaction, id, &order, &moved)?;
        transaction.commit()?;
        Ok(true)
    }

    // --- the mixed list ---

    /// The internet sources chosen by hand, by satellite channel key. A name of "" is none.
    pub fn backup_choices(&self) -> Result<HashMap<String, (i64, String)>> {
        let mut statement = self.connection.prepare("SELECT channel_key, source_id, channel_name FROM backup_pref")?;
        let rows = statement.query_map([], |row| Ok((text(row, 0)?, (row.get(1)?, text(row, 2)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Chooses a satellite channel's internet source: a channel, none (no channel with `none`), or back
    /// to the automatic one (no channel without it).
    pub fn set_backup_choice(&self, channel_key: &str, channel: Option<&IptvChannel>, none: bool) -> Result<()> {
        if channel.is_none() && !none {
            self.connection
                .execute("DELETE FROM backup_pref WHERE channel_key = $key", named_params! {"$key": channel_key})?;
            return Ok(());
        }
        self.connection.execute(
            "INSERT INTO backup_pref (channel_key, source_id, channel_name) VALUES ($key, $source, $name)
             ON CONFLICT(channel_key) DO UPDATE SET source_id = excluded.source_id, channel_name = excluded.channel_name",
            named_params! {
                "$key": channel_key,
                "$source": channel.map_or(0, |c| c.source_id),
                "$name": channel.map_or("", |c| c.name.as_str()),
            },
        )?;
        Ok(())
    }

    /// The mixed list's numbers as the user arranged it, by channel key; empty while it is not arranged.
    pub fn mixed_places(&self) -> Result<HashMap<String, i32>> {
        let mut statement = self.connection.prepare("SELECT channel_key, number FROM mixed_place")?;
        let rows = statement.query_map([], |row| Ok((text(row, 0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps these channels' numbers in the mixed list, the others' as they were.
    pub fn set_mixed_places<K: AsRef<str>>(&self, places: impl IntoIterator<Item = (K, i32)>) -> Result<()> {
        let transaction = self.begin()?;
        {
            let mut upsert = transaction.prepare(
                "INSERT INTO mixed_place (channel_key, number) VALUES ($key, $number)
                 ON CONFLICT(channel_key) DO UPDATE SET number = excluded.number",
            )?;
            for (key, number) in places {
                upsert.execute(named_params! {"$key": key.as_ref(), "$number": number})?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Forgets these channels' numbers in the mixed list; one that is only there by hand leaves it.
    pub fn remove_mixed_places<K: AsRef<str>>(&self, keys: impl IntoIterator<Item = K>) -> Result<()> {
        let transaction = self.begin()?;
        {
            let mut delete = transaction.prepare("DELETE FROM mixed_place WHERE channel_key = $key")?;
            for key in keys {
                delete.execute(named_params! {"$key": key.as_ref()})?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// The mixed list put together by itself again: the satellite's numbers, the internet channels after them.
    pub fn clear_mixed_places(&self) -> Result<()> {
        self.connection.execute("DELETE FROM mixed_place", [])?;
        Ok(())
    }

    // --- arranging ---

    /// Every source's groups, with their channels counted, in the order the list shows them.
    pub fn groups(&self) -> Result<Vec<IptvGroup>> {
        let mut statement = self.connection.prepare(
            "SELECT c.source_id, s.name, c.group_title, COUNT(*), COALESCE(gp.hidden, 0)
             FROM channel c
             JOIN source s ON s.id = c.source_id
             LEFT JOIN group_pref gp ON gp.source_id = c.source_id AND gp.group_title = c.group_title
             GROUP BY c.source_id, c.group_title
             ORDER BY s.position, s.id, COALESCE(gp.position, 1000000 + MIN(c.position)), c.group_title",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(IptvGroup {
                source_id: row.get(0)?,
                source_name: text(row, 1)?,
                title: text(row, 2)?,
                channels: row.get(3)?,
                hidden: row.get::<_, i32>(4)? != 0,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_groups_hidden<S: AsRef<str>>(&self, source_id: i64, titles: &[S], hidden: bool) -> Result<()> {
        let transaction = self.begin()?;
        for title in titles {
            transaction.execute(
                "INSERT INTO group_pref (source_id, group_title, hidden) VALUES ($source, $title, $hidden)
                 ON CONFLICT(source_id, group_title) DO UPDATE SET hidden = excluded.hidden",
                named_params! {"$source": source_id, "$title": title.as_ref(), "$hidden": i32::from(hidden)},
            )?;
        }
        transaction.commit()?;
        events::synced_change();
        Ok(())
    }

    /// Moves a group among its source's shown groups, giving every group of the source a place; groups added
    /// later come after them. False when it cannot go that way.
    pub fn move_group(&self, source_id: i64, title: &str, how: IptvMove) -> Result<bool> {
        let groups: Vec<IptvGroup> = self.groups()?.into_iter().filter(|group| group.source_id == source_id).collect();
        let Some(at) = groups.iter().position(|group| group.title == title) else {
            return Ok(false);
        };
        let Some(order) = reordered(&groups, at, how, |group| !group.hidden) else {
            return Ok(false);
        };

        let transaction = self.begin()?;
        for (i, group) in order.iter().enumerate() {
            transaction.execute(
                "INSERT INTO group_pref (source_id, group_title, position) VALUES ($source, $title, $position)
                 ON CONFLICT(source_id, group_title) DO UPDATE SET position = excluded.position",
                named_params! {"$source": source_id, "$title": group.title, "$position": i as i64 + 1},
            )?;
        }

        // An order of the user's own across groups: the group's channels go together, next to the
        // group they now come before or after.
        if has_list_order(&transaction)? {
            let all = channels_in(&transaction)?;
            let to = order.iter().position(|group| group.title == title).unwrap_or(0);
            let in_group = |channel: &(i64, String, String), group: &str| channel.0 == source_id && channel.2 == group;
            let block: Vec<_> = all.iter().filter(|c| in_group(c, title)).cloned().collect();
            let mut rest: Vec<_> = all.iter().filter(|c| !in_group(c, title)).cloned().collect();
            let mut into = None;
            if to + 1 < order.len() {
                into = rest.iter().position(|c| in_group(c, &order[to + 1].title));
            }
            if into.is_none() && to > 0 {
                into = rest.iter().rposition(|c| in_group(c, &order[to - 1].title)).map(|last| last + 1);
            }
            if let Some(into) = into.filter(|_| !block.is_empty()) {
                rest.splice(into..into, block);
                let order: Vec<(i64, String)> = rest.into_iter().map(|(source, name, _)| (source, name)).collect();
                write_list_order(&transaction, &order)?;
            }
        }

        transaction.commit()?;
        events::synced_change();
        Ok(true)
    }

    /// Moves a channel past its nearest shown neighbour in the whole list, its group or not, or to the top
    /// or bottom of it; every channel is given its place then. False when it cannot go that way.
    pub fn move_channel(&self, source_id: i64, channel_name: &str, how: IptvMove) -> Result<bool> {
        let all = self.channels()?;
        let Some(at) = all.iter().position(|c| c.source_id == source_id && c.name == channel_name) else {
            return Ok(false);
        };
        let Some(order) = reordered(&all, at, how, |c| !c.hidden && !c.group_hidden) else {
            return Ok(false);
        };
        let transaction = self.begin()?;
        let order: Vec<(i64, String)> = order.into_iter().map(|c| (c.source_id, c.name)).collect();
        write_list_order(&transaction, &order)?;
        transaction.commit()?;
        Ok(true)
    }

    /// Puts internet channels together at the top or bottom of the whole IPTV list, or next to another channel,
    /// across groups and playlists, keeping their order. False when none of them is in it.
    pub fn place_in_list(
        &self,
        channels: &[(i64, String)],
        place: IptvPlace,
        anchor: Option<&(i64, String)>,
    ) -> Result<bool> {
        let order: Vec<(i64, String)> = self.channels()?.into_iter().map(|c| (c.source_id, c.name)).collect();
        let moving: HashSet<&(i64, String)> = channels.iter().collect();
        let placed: Vec<(i64, String)> = order.iter().filter(|c| moving.contains(c)).cloned().collect();
        if placed.is_empty() {
            return Ok(false);
        }
        let mut rest: Vec<(i64, String)> = order.iter().filter(|c| !moving.contains(c)).cloned().collect();
        let at = insertion_point(&rest, place, anchor.and_then(|anchor| rest.iter().position(|c| c == anchor)));
        rest.splice(at..at, placed);

        let transaction = self.begin()?;
        write_list_order(&transaction, &rest)?;
        transaction.commit()?;
        Ok(true)
    }

    /// Back to the playlists' order, group by group, as the list was before it was arranged across them.
    pub fn clear_list_order(&self) -> Result<()> {
        self.connection.execute("DELETE FROM list_order", [])?;
        Ok(())
    }

    pub fn has_list_order(&self) -> Result<bool> {
        Ok(has_list_order(&self.connection)?)
    }
}

fn insertion_point<T>(rest: &[T], place: IptvPlace, anchor_at: Option<usize>) -> usize {
    match (place, anchor_at) {
        (IptvPlace::Top, _) => 0,
        (IptvPlace::Before, Some(i)) => i,
        (IptvPlace::After, Some(i)) => i + 1,
        _ => rest.len(),
    }
}

fn has_list_order(connection: &rusqlite::Connection) -> rusqlite::Result<bool> {
    connection.query_row("SELECT EXISTS (SELECT 1 FROM list_order)", [], |row| Ok(row.get::<_, i64>(0)? != 0))
}

/// Every channel's identity and group in the list's order.
fn channels_in(transaction: &Transaction) -> rusqlite::Result<Vec<(i64, String, String)>> {
    let mut statement =
        transaction.prepare(&format!("SELECT c.source_id, c.name, c.group_title {ORDERED_CHANNELS}"))?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, text(row, 1)?, text(row, 2)?)))?;
    rows.collect()
}

/// Writes the whole list's order: only the channels whose stored place is not already theirs, so a move
/// writes the stretch it changed, and the first one every channel.
fn write_list_order(transaction: &Transaction, order: &[(i64, String)]) -> rusqlite::Result<()> {
    let mut stored: HashMap<(i64, String), i64> = HashMap::new();
    {
        let mut read = transaction.prepare("SELECT source_id, channel_name, position FROM list_order")?;
        let mut rows = read.query([])?;
        while let Some(row) = rows.next()? {
            stored.insert((row.get(0)?, text(row, 1)?), row.get(2)?);
        }
    }
    let mut upsert = transaction.prepare(
        "INSERT INTO list_order (source_id, channel_name, position) VALUES ($source, $name, $position)
         ON CONFLICT(source_id, channel_name) DO UPDATE SET position = excluded.position",
    )?;
    for (i, channel) in order.iter().enumerate() {
        let position = i as i64 + 1;
        if stored.get(channel) == Some(&position) {
            continue;
        }
        upsert.execute(named_params! {"$source": channel.0, "$name": channel.1, "$position": position})?;
    }
    Ok(())
}

fn write_custom_list_order(
    transaction: &Transaction,
    id: i64,
    previous: &[String],
    order: &[String],
) -> rusqlite::Result<()> {
    let mut update = transaction
        .prepare("UPDATE custom_list_item SET position = $position WHERE list_id = $id AND channel_key = $key")?;
    for (i, key) in order.iter().enumerate() {
        if previous.get(i) == Some(key) {
            continue;
        }
        update.execute(named_params! {"$id": id, "$position": i as i64 + 1, "$key": key})?;
    }
    Ok(())
}

/// The order after one item moves past its nearest shown neighbour that way (or before the first, after
/// the last shown one), or none when there is none. Hidden items keep their places among the rest.
pub fn reordered<T: Clone>(items: &[T], at: usize, how: IptvMove, shown: impl Fn(&T) -> bool) -> Option<Vec<T>> {
    let target = match how {
        IptvMove::Up => (0..at).rev().find(|&i| shown(&items[i])),
        IptvMove::Down => (at + 1..items.len()).find(|&i| shown(&items[i])),
        IptvMove::Top => (0..at).find(|&i| shown(&items[i])),
        IptvMove::Bottom => (at + 1..items.len()).rev().find(|&i| shown(&items[i])),
    }?;
    let mut order = items.to_vec();
    let item = order.remove(at);
    order.insert(target, item);
    Some(order)
}
