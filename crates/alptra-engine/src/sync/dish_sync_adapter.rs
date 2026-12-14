//! The satellite channel list as one record, in the Android app's shape: the catalogue's list
//! tables row by row, columns in lower camel case with values as stored, satellites by orbital position rather than
//! id. The wiring (LNB and DiSEqC) stays on each device.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{named_params, params_from_iter, Connection};
use serde_json::{Number, Value};

use super::settings_sync_adapter::open_catalogue;
use super::sync_format::{self, JsonObject};
use crate::text;

pub const KEY: &str = "dish";

/// The tables the block carries besides the satellites, in its order.
const TABLES: [&str; 6] = ["transponder", "channel", "tkgs_transponder", "tkgs_list", "tkgs_category", "tkgs_service"];

/// What a satellite added from another device is wired as: a universal LNB, no DiSEqC.
const LNB_LOW: i64 = 9750;
const LNB_HIGH: i64 = 10600;
const LNB_SWITCH: i64 = 11700;

struct LocalSatellite {
    id: i64,
    orbital: i32,
    name: String,
    tkgs_mode: i64,
    selected_tkgs: i64,
    hidden: i64,
}

/// The block, or none while there is no satellite (nothing worth a record). Rows are sorted by satellite, then
/// list, then place, so an unchanged list always gives the same block and is not sent again.
pub fn snapshot(catalog_path: &Path) -> Result<Option<JsonObject>> {
    let connection = open_catalogue(catalog_path, false)?;
    let mut satellites = satellites(&connection)?;
    if satellites.is_empty() {
        return Ok(None);
    }

    let orbital_of: HashMap<i64, i32> = satellites.iter().map(|satellite| (satellite.id, satellite.orbital)).collect();
    satellites.sort_by_key(|satellite| (satellite.orbital, satellite.id));
    let listed: Vec<Value> = satellites
        .iter()
        .map(|satellite| {
            let mut item = JsonObject::new();
            item.insert("orbital".into(), Value::from(satellite.orbital));
            item.insert("name".into(), Value::String(satellite.name.clone()));
            item.insert("tkgsMode".into(), Value::from(satellite.tkgs_mode));
            item.insert("selectedTkgs".into(), Value::from(satellite.selected_tkgs));
            item.insert("hidden".into(), Value::from(satellite.hidden));
            Value::Object(item)
        })
        .collect();

    let mut block = JsonObject::new();
    block.insert("satellites".into(), Value::Array(listed));
    for table in TABLES {
        let columns = columns(&connection, table)?;
        let mut rows: Vec<JsonObject> = Vec::new();
        if !columns.is_empty() {
            let select: Vec<String> = columns.iter().map(|column| typed(column)).collect();
            let sql = format!("SELECT {} FROM \"{table}\"", select.join(", "));
            let mut statement = connection.prepare(&sql)?;
            let mut result = statement.query([])?;
            while let Some(reader) = result.next()? {
                let mut row = JsonObject::new();
                let mut placed = true;
                for (i, column) in columns.iter().enumerate() {
                    let kind: String = reader.get(i * 2)?;
                    let value = value(&kind, reader.get_ref(i * 2 + 1)?);
                    if column == "satellite_id" {
                        // A row of a satellite that is not there belongs to nothing.
                        match value.as_ref().and_then(Value::as_i64).and_then(|id| orbital_of.get(&id)) {
                            Some(orbital) => {
                                row.insert("orbital".into(), Value::from(*orbital));
                            }
                            None => placed = false,
                        }
                        continue;
                    }
                    if kind != "blob" {
                        row.insert(camel(column), value.unwrap_or(Value::Null));
                    }
                }
                if placed {
                    rows.push(row);
                }
            }
        }
        rows.sort_by_key(|row| (whole(row, "orbital"), whole(row, "listPosition"), whole(row, "position")));
        block.insert(table.into(), Value::Array(rows.into_iter().map(Value::Object).collect()));
    }

    // No channels is no list: an emptied device (a reset, a satellite chosen and nothing scanned yet) must not
    // publish an empty block that, being the newest, replaces every other device's list.
    Ok(has_channels(&block).then_some(block))
}

/// A list has channels: scanned ones, or the operator's (TKGS) services.
fn has_channels(block: &JsonObject) -> bool {
    let filled = |name: &str| block.get(name).and_then(Value::as_array).is_some_and(|rows| !rows.is_empty());
    filled("channel") || filled("tkgs_service")
}

/// Puts another device's list in. Satellites match by orbital position: a missing one is added with a universal LNB
/// and no DiSEqC, an existing one keeps its wiring. The block's satellites' list rows are replaced, others are kept.
/// Written past the catalogue's writer on purpose, so it is not taken for a local change.
pub fn apply(catalog_path: &Path, block: &JsonObject) -> Result<()> {
    let Some(Value::Array(listed)) = block.get("satellites") else {
        return Ok(());
    };

    // An empty list (written by an older version) takes nothing away from this device's own.
    if !has_channels(block) {
        return Ok(());
    }

    let mut connection = open_catalogue(catalog_path, true)?;
    let transaction = connection.transaction()?;
    let local = satellites(&transaction)?;
    let mut by_orbital: HashMap<i32, i64> = HashMap::new();
    for satellite in &local {
        by_orbital.entry(satellite.orbital).or_insert(satellite.id);
    }

    // The first satellite of an empty list is id 0, which "selected_satellite" means by default.
    let mut next_id = local.iter().map(|satellite| satellite.id).max().map_or(0, |id| id + 1);
    let mut ids: HashSet<i64> = HashSet::new();
    for satellite in listed.iter().filter_map(Value::as_object) {
        let Some(found) = number(satellite.get("orbital")) else {
            continue;
        };
        let orbital = found as i32;
        let name = satellite.get("name").and_then(Value::as_str);
        let tkgs_mode = number(satellite.get("tkgsMode")).unwrap_or(0) as i32;
        let selected_tkgs = number(satellite.get("selectedTkgs")).unwrap_or(0) as i32;
        let hidden = number(satellite.get("hidden")).unwrap_or(0) as i32;
        let id = match by_orbital.get(&orbital) {
            Some(&id) => {
                transaction.execute(
                    "UPDATE satellite SET name = COALESCE($name, name), tkgs_mode = $mode, selected_tkgs = $selected,
                                          hidden = $hidden
                     WHERE id = $id",
                    named_params! {
                        "$name": name, "$mode": tkgs_mode, "$selected": selected_tkgs, "$hidden": hidden, "$id": id,
                    },
                )?;
                id
            }
            None => {
                let id = next_id;
                next_id += 1;
                transaction.execute(
                    "INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch,
                                            hidden, tkgs_mode, selected_tkgs)
                     VALUES ($id, $name, $orbital, 0, $low, $high, $switch, $hidden, $mode, $selected)",
                    named_params! {
                        "$id": id,
                        "$name": name.unwrap_or(""),
                        "$orbital": orbital,
                        "$low": LNB_LOW,
                        "$high": LNB_HIGH,
                        "$switch": LNB_SWITCH,
                        "$hidden": hidden,
                        "$mode": tkgs_mode,
                        "$selected": selected_tkgs,
                    },
                )?;
                by_orbital.insert(orbital, id);
                id
            }
        };
        ids.insert(id);
    }

    if ids.is_empty() {
        return Ok(());
    }

    let within = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    for table in TABLES {
        let columns = columns(&transaction, table)?;
        if columns.is_empty() {
            continue;
        }

        let rows: Vec<&JsonObject> = block
            .get(table)
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(Value::as_object).collect())
            .unwrap_or_default();
        let rows: Vec<&JsonObject> = rows
            .into_iter()
            .filter(|row| {
                number(row.get("orbital"))
                    .and_then(|orbital| by_orbital.get(&(orbital as i32)))
                    .is_some_and(|id| ids.contains(id))
            })
            .collect();
        transaction.execute(&format!("DELETE FROM \"{table}\" WHERE satellite_id IN ({within})"), [])?;
        if table == "channel" {
            make_room(&transaction, &rows)?;
        }

        for row in rows {
            let orbital = number(row.get("orbital")).unwrap_or(0) as i32;
            let mut names = vec!["satellite_id".to_owned()];
            let mut values = vec![SqlValue::Integer(by_orbital[&orbital])];
            for (field, value) in row {
                let column = snake(field);
                if field == "orbital" || column == "satellite_id" || !columns.contains(&column) {
                    continue;
                }
                names.push(column);
                values.push(stored(value));
            }

            let quoted: Vec<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
            let places: Vec<String> = (0..names.len()).map(|i| format!("?{}", i + 1)).collect();
            let sql =
                format!("INSERT OR REPLACE INTO \"{table}\" ({}) VALUES ({})", quoted.join(", "), places.join(", "));
            transaction.execute(&sql, params_from_iter(values))?;
        }
    }

    transaction.commit()?;
    Ok(())
}

/// A channel's position is its key across every satellite. One of a satellite the block does not carry, standing
/// where the block puts a channel, is moved after the last rather than overwritten.
fn make_room(connection: &Connection, rows: &[&JsonObject]) -> Result<()> {
    let wanted: HashSet<i64> = rows.iter().filter_map(|row| number(row.get("position"))).collect();
    let Some(&highest) = wanted.iter().max() else {
        return Ok(());
    };

    let mut taken = Vec::new();
    let mut end = highest;
    {
        let mut read = connection.prepare("SELECT position FROM channel ORDER BY position")?;
        let mut result = read.query([])?;
        while let Some(row) = result.next()? {
            let position: i64 = row.get(0)?;
            end = end.max(position);
            if wanted.contains(&position) {
                taken.push(position);
            }
        }
    }

    for position in taken {
        end += 1;
        connection.execute(
            "UPDATE channel SET position = $end WHERE position = $position",
            named_params! {"$end": end, "$position": position},
        )?;
    }
    Ok(())
}

fn satellites(connection: &Connection) -> Result<Vec<LocalSatellite>> {
    let mut statement = connection.prepare(
        "SELECT id, orbital_tenths, CAST(name AS BLOB), tkgs_mode, selected_tkgs, hidden FROM satellite ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| {
        let name = match row.get_ref(2)? {
            ValueRef::Blob(bytes) | ValueRef::Text(bytes) => text::decode_dtv(bytes),
            _ => String::new(),
        };
        Ok(LocalSatellite {
            id: row.get(0)?,
            orbital: row.get(1)?,
            name,
            tkgs_mode: row.get(3)?,
            selected_tkgs: row.get(4)?,
            hidden: row.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A table's columns in their order; none for a table this database does not have.
fn columns(connection: &Connection, table: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare("SELECT name FROM pragma_table_info($table) ORDER BY cid")?;
    let rows = statement.query_map(named_params! {"$table": table}, |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A column read with its storage class, text as its bytes: the native application wrote Latin-5 into columns
/// SQLite takes for UTF-8, so text is decoded as the program decodes it everywhere, not by SQLite.
fn typed(column: &str) -> String {
    let quoted = format!("\"{column}\"");
    format!("typeof({quoted}), CASE WHEN typeof({quoted}) = 'text' THEN CAST({quoted} AS BLOB) ELSE {quoted} END")
}

fn value(kind: &str, value: ValueRef) -> Option<Value> {
    match (kind, value) {
        ("integer", ValueRef::Integer(number)) => Some(Value::from(number)),
        ("real", ValueRef::Real(number)) => Number::from_f64(number).map(Value::Number),
        ("text", ValueRef::Blob(bytes) | ValueRef::Text(bytes)) => Some(Value::String(text::decode_dtv(bytes))),
        _ => None,
    }
}

/// A value of the block as SQLite keeps it: integers stay integers, text is written as UTF-8, which the native
/// application reads first.
fn stored(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::String(text) => SqlValue::Text(text.clone()),
        Value::Bool(flag) => SqlValue::Integer(i64::from(*flag)),
        Value::Number(number) => match number.as_i64() {
            Some(whole) => SqlValue::Integer(whole),
            None => SqlValue::Real(number.as_f64().unwrap_or(0.0)),
        },
        other => SqlValue::Text(sync_format::to_json_string(other)),
    }
}

fn number(node: Option<&Value>) -> Option<i64> {
    node.and_then(Value::as_f64).map(|number| number as i64)
}

fn whole(row: &JsonObject, field: &str) -> i64 {
    number(row.get(field)).unwrap_or(0)
}

/// `symbol_rate` to `symbolRate`.
fn camel(column: &str) -> String {
    let mut words = column.split('_');
    let mut text = words.next().unwrap_or_default().to_owned();
    for word in words.filter(|word| !word.is_empty()) {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            text.extend(first.to_uppercase());
            text.push_str(chars.as_str());
        }
    }
    text
}

/// `symbolRate` to `symbol_rate`.
fn snake(field: &str) -> String {
    let mut text = String::with_capacity(field.len() + 4);
    for c in field.chars() {
        if c.is_ascii_uppercase() {
            text.push('_');
            text.push(c.to_ascii_lowercase());
        } else {
            text.push(c);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_names() {
        assert_eq!(camel("symbol_rate"), "symbolRate");
        assert_eq!(camel("tkgs__mode"), "tkgsMode");
        assert_eq!(camel("name"), "name");
        assert_eq!(snake("symbolRate"), "symbol_rate");
        assert_eq!(snake("listPosition"), "list_position");
        assert_eq!(snake(&camel("ca_system_id")), "ca_system_id");
    }
}
