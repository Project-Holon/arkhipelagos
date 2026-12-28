//! The gates: people and places that ask for a key item or a Badge, as the
//! logic of data/world/connections.json expects. data/script/gates.txt
//! holds them and explains its own format.

use std::collections::BTreeMap;

use arkh_script::edit::{self, cmd_label, Detour, Replace, RESUME};
use arkh_script::{Family, Item, Script, Value};

use crate::events::Events;

pub const EVENTS: &str = "a/1/2/5";
const SRC: &str = include_str!("../../../data/script/gates.txt");

/// The items' descriptions, file 53 of a/0/0/2.
const ITEM_TEXT: (u32, u32) = (2, 53);

/// A line of the mod put into one of the game's text files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// 2 (a/0/0/2) or 3 (a/0/0/3)
    pub archive: u32,
    pub file: u32,
    pub entry: u32,
    /// its id in lines/*.json, or item:N for the name of item N
    pub id: &'static str,
}

#[derive(Debug)]
enum Edit {
    Person(usize, Vec<(&'static str, Set)>),
    Trigger(usize, Vec<(&'static str, Set)>),
    TriggerOff(usize),
    Load(u16, &'static str),
}

#[derive(Debug)]
enum Set {
    Num(u16),
    Script(&'static str),
}

/// Commands of the game's own scripts that the gates change.
#[derive(Debug)]
pub struct Change {
    pub member: u32,
    /// how many places hold `old`
    places: usize,
    /// a command and its numbers, None for any
    old: Vec<(&'static str, Vec<Option<u32>>)>,
    new: New,
}

#[derive(Debug)]
enum New {
    /// the same number of commands, each as long as the one it replaces;
    /// one command may become several
    Swap(Vec<Item>),
    /// a listing that runs instead
    Code(String),
}

impl Change {
    /// The edits of a member's script; `label` starts the names of the
    /// labels they add.
    pub fn edits(
        &self,
        s: &Script,
        label: &str,
        detours: &mut Vec<Detour>,
        replaces: &mut Vec<Replace>,
    ) -> Result<(), String> {
        let n = self.old.len();
        let here = |at: usize| {
            self.old.iter().enumerate().all(|(i, (name, args))| {
                edit::cmd_at(s, at + i).is_some_and(|(c, a)| {
                    c == *name
                        && a.len() == args.len()
                        && a.iter().zip(args).all(|(x, y)| y.is_none_or(|y| y == *x))
                })
            })
        };
        let at: Vec<usize> = (0..edit::cmd_items(s).len()).filter(|&at| here(at)).collect();
        if at.len() != self.places {
            return Err(format!("{} in {} places, not {}", self.old[0].0, at.len(), self.places));
        }
        for (k, at) in at.into_iter().enumerate() {
            match &self.new {
                New::Swap(new) if n == 1 => replaces.push(Replace { at, with: new.clone() }),
                New::Swap(new) => replaces.extend(
                    new.iter().enumerate().map(|(i, it)| Replace { at: at + i, with: vec![it.clone()] }),
                ),
                New::Code(text) => {
                    let part = arkh_script::from_text(text).map_err(|e| e.0)?;
                    let mut body = part.items;
                    for it in &mut body {
                        match it {
                            Item::Label(l) => *l = format!("{label}{k}_{l}"),
                            Item::Cmd { args, .. } => {
                                for a in args {
                                    if let Value::Label(l) = a {
                                        *l = format!("{label}{k}_{l}");
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    body.push(cmd_label("SCRIPT_WORK_CmdJump", RESUME));
                    detours.push(Detour { at, cover: n, body, resume: Some(at + n) });
                }
            }
        }
        Ok(())
    }
}

/// The commands of a line, `/` between them.
fn commands(words: &[&'static str]) -> Result<Vec<(&'static str, Vec<Option<u32>>)>, String> {
    words
        .split(|w| *w == "/")
        .map(|c| {
            let (name, args) = c.split_first().ok_or("an empty command")?;
            let args = args
                .iter()
                .map(|a| if *a == "*" { Ok(None) } else { num(a).map(Some) })
                .collect::<Result<_, _>>()?;
            Ok((*name, args))
        })
        .collect()
}

fn swap(words: &[&'static str]) -> Result<Change, String> {
    let (head, new) = words.split_at(words.iter().position(|w| *w == "=>").ok_or("no =>")?);
    let new = commands(&new[1..])?
        .into_iter()
        .map(|(name, args)| {
            let args: Option<Vec<u32>> = args.into_iter().collect();
            Ok(edit::cmd(name, &args.ok_or("a new command holds *")?))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let c = change(head, New::Swap(new))?;
    match &c.new {
        New::Swap(new) if c.old.len() > 1 && new.len() != c.old.len() => {
            Err("another number of commands".into())
        }
        _ => Ok(c),
    }
}

fn change(words: &[&'static str], new: New) -> Result<Change, String> {
    match words {
        [m, places, old @ ..] => Ok(Change {
            member: num(m)?,
            places: num(places)? as usize,
            old: commands(old)?,
            new,
        }),
        _ => Err("a member and a number of places first".into()),
    }
}

#[derive(Debug, Default)]
pub struct Gate {
    pub name: &'static str,
    pub zone: u32,
    pub scripts: u32,
    pub events: u32,
    text: u32,
    pub lines: Vec<Line>,
    /// (member, item): the member's scripts do not take the item
    pub keep: Vec<(u32, u32)>,
    pub changes: Vec<Change>,
    edits: Vec<Edit>,
    /// name, listing
    code: Vec<(&'static str, String)>,
}

/// The line id of an item's name.
fn item_name(i: &str) -> Result<&'static str, String> {
    let n = num(i)?;
    Ok(Box::leak(format!("item:{n}").into_boxed_str()))
}

fn num(s: &str) -> Result<u32, String> {
    match s.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16),
        None => s.parse(),
    }
    .map_err(|_| format!("bad number {s}"))
}

fn sets(words: &[&'static str]) -> Result<Vec<(&'static str, Set)>, String> {
    words
        .iter()
        .map(|w| {
            let (k, v) = w.split_once('=').ok_or(format!("{w}: key=value"))?;
            let set = match num(v) {
                Ok(n) => Set::Num(u16::try_from(n).map_err(|_| format!("{w}: too large"))?),
                Err(_) if k == "script" => Set::Script(v),
                Err(e) => return Err(e),
            };
            Ok((k, set))
        })
        .collect()
}

pub fn gates() -> Result<Vec<Gate>, String> {
    let mut out: Vec<Gate> = Vec::new();
    let mut code: Option<(&'static str, String)> = None;
    for (n, raw) in SRC.lines().enumerate() {
        let fail = |e: String| format!("gates.txt line {}: {e}", n + 1);
        let line = raw.split(';').next().unwrap_or("").trim();
        let words: Vec<&'static str> = line.split_whitespace().collect();
        if let Some((_, text)) = &mut code {
            let g = out.last_mut().ok_or_else(|| fail("no gate".into()))?;
            if line == "end script" {
                g.code.extend(code.take());
            } else if let ("end at", Some(Change { new: New::Code(t), .. })) = (line, g.changes.last_mut()) {
                *t = std::mem::take(text);
                code = None;
            } else {
                text.push_str(line);
                text.push('\n');
            }
            continue;
        }
        if let ["gate", name] = words[..] {
            out.push(Gate {
                name,
                ..Gate::default()
            });
            continue;
        }
        if words.is_empty() {
            continue;
        }
        let g = out.last_mut().ok_or_else(|| fail("no gate".into()))?;
        let mut one = || -> Result<(), String> {
            match words[..] {
                ["zone", z] => g.zone = num(z)?,
                ["scripts", m] => g.scripts = num(m)?,
                ["events", e] => g.events = num(e)?,
                ["text", f] => g.text = num(f)?,
                ["line", e, id] => g.lines.push(Line {
                    archive: 3,
                    file: g.text,
                    entry: num(e)?,
                    id,
                }),
                ["itemname", e, i] => g.lines.push(Line {
                    archive: 3,
                    file: g.text,
                    entry: num(e)?,
                    id: item_name(i)?,
                }),
                ["item", i, id] => g.lines.push(Line {
                    archive: ITEM_TEXT.0,
                    file: ITEM_TEXT.1,
                    entry: num(i)?,
                    id,
                }),
                ["keep", m, i] => g.keep.push((num(m)?, num(i)?)),
                ["npc", i, ref rest @ ..] => {
                    g.edits.push(Edit::Person(num(i)? as usize, sets(rest)?))
                }
                ["trigger", i, "off"] => g.edits.push(Edit::TriggerOff(num(i)? as usize)),
                ["trigger", i, ref rest @ ..] => {
                    g.edits.push(Edit::Trigger(num(i)? as usize, sets(rest)?))
                }
                ["load", k, s] => g.edits.push(Edit::Load(num(k)? as u16, s)),
                ["script", s] => code = Some((s, String::new())),
                ["swap", ref rest @ ..] => g.changes.push(swap(rest)?),
                ["at", ref rest @ ..] => {
                    g.changes.push(change(rest, New::Code(String::new()))?);
                    code = Some(("at", String::new()));
                }
                _ => return Err(format!("unknown line: {line}")),
            }
            Ok(())
        };
        one().map_err(fail)?;
    }
    match code {
        Some((s, _)) => Err(format!("gates.txt: script {s} has no end")),
        None => Ok(out),
    }
}

/// The lines the gates say, for the text files.
pub fn lines() -> Result<Vec<Line>, String> {
    Ok(gates()?.into_iter().flat_map(|g| g.lines).collect())
}

/// Add the scripts of each gate of member `m` after the member's own code.
pub fn add_scripts(m: u32, s: &mut Script, family: Family, gates: &[Gate]) -> Result<(), String> {
    let own = s.entries.clone();
    for g in gates.iter().filter(|g| g.scripts == m) {
        for (name, text) in &g.code {
            let fail = |e: String| format!("gate {}, script {name}: {e}", g.name);
            let mut src = text.clone();
            for l in &g.lines {
                src = src.replace(&format!("#{} ", l.id), &format!("{} ", l.entry));
            }
            if let Some(at) = src.find('#') {
                return Err(fail(format!(
                    "no line {}",
                    src[at..].split_whitespace().next().unwrap_or("")
                )));
            }
            let part = arkh_script::from_text(&src).map_err(|e| fail(e.0))?;
            let here = |l: &str| format!("Ark_{}_{name}_{l}", g.name);
            s.entries.push(here(""));
            s.items.push(Item::Label(here("")));
            for mut it in part.items {
                // movement lists are u16s: they start at an even place
                if matches!(it, Item::Data { .. })
                    && edit::code_size(s, family).map_err(|e| fail(e.0))? % 2 == 1
                {
                    let at =
                        s.items.len() - usize::from(matches!(s.items.last(), Some(Item::Label(_))));
                    s.items.insert(at, Item::Raw(vec![0]));
                }
                match &mut it {
                    Item::Label(l) => *l = here(l),
                    Item::Cmd { args, .. } => {
                        for a in args {
                            let Value::Label(l) = a else { continue };
                            *l = match l.strip_prefix("entry:") {
                                Some(n) => {
                                    let n = num(n).map_err(fail)? as usize;
                                    own.get(n.wrapping_sub(1))
                                        .ok_or_else(|| fail(format!("no script {n}")))?
                                        .clone()
                                }
                                None => here(l),
                            };
                        }
                    }
                    _ => {}
                }
                s.items.push(it);
            }
        }
    }
    Ok(())
}

/// The changed events members. `entries` gives each script member's own
/// number of scripts (before `add_scripts`).
pub fn events(
    gates: &[Gate],
    entries: &BTreeMap<u32, usize>,
    get: &dyn Fn(u32) -> Option<Vec<u8>>,
) -> Result<Vec<(u32, Vec<u8>)>, String> {
    // the number each added script gets, in the order add_scripts adds them
    let mut next = entries.clone();
    let mut number: BTreeMap<(&str, &str), u16> = BTreeMap::new();
    for g in gates {
        for (name, _) in &g.code {
            let n = next
                .get_mut(&g.scripts)
                .ok_or(format!("gate {}: member {} not loaded", g.name, g.scripts))?;
            *n += 1;
            number.insert((g.name, name), *n as u16);
        }
    }
    let mut out: BTreeMap<u32, Events> = BTreeMap::new();
    for g in gates {
        let fail = |e: String| format!("gate {}: {e}", g.name);
        if g.edits.is_empty() {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(v) = out.entry(g.events) {
            let d =
                get(g.events).ok_or_else(|| fail(format!("events member {} missing", g.events)))?;
            v.insert(Events::parse(&d).map_err(fail)?);
        }
        let ev = out.get_mut(&g.events).expect("just added");
        let value = |v: &Set| match v {
            Set::Num(n) => Ok(*n),
            Set::Script(s) => number
                .get(&(g.name, s))
                .copied()
                .ok_or_else(|| fail(format!("no script {s}"))),
        };
        let mut off = Vec::new();
        for e in &g.edits {
            match e {
                Edit::Person(i, sets) => {
                    if *i == ev.people.len() {
                        let mut row = [0; 18];
                        row[0] = *i as u16;
                        ev.people.push(row);
                    }
                    let row = ev
                        .people
                        .get_mut(*i)
                        .ok_or_else(|| fail(format!("no person {i}")))?;
                    if row[0] as usize != *i {
                        return Err(fail(format!("person {i} has the id {}", row[0])));
                    }
                    for (k, v) in sets {
                        let at = match *k {
                            "sprite" => 1,
                            "move" => 2,
                            "flag" => 4,
                            "script" => 5,
                            "dir" => 6,
                            "lx" => 10,
                            "lz" => 11,
                            "x" => 14,
                            "z" => 15,
                            "y" => 17,
                            _ => return Err(fail(format!("a person has no {k}"))),
                        };
                        row[at] = value(v)?;
                    }
                }
                Edit::Trigger(i, sets) => {
                    if *i == ev.triggers.len() {
                        ev.triggers.push([0; 11]);
                    }
                    let row = ev
                        .triggers
                        .get_mut(*i)
                        .ok_or_else(|| fail(format!("no trigger {i}")))?;
                    for (k, v) in sets {
                        let at = match *k {
                            "script" => 0,
                            "value" => 1,
                            "work" => 2,
                            "x" => 5,
                            "z" => 6,
                            "w" => 7,
                            "h" => 8,
                            "y" => 9,
                            _ => return Err(fail(format!("a trigger has no {k}"))),
                        };
                        row[at] = value(v)?;
                    }
                }
                Edit::TriggerOff(i) => off.push(*i),
                Edit::Load(kind, s) => ev.set_load(*kind, value(&Set::Script(s))?),
            }
        }
        off.sort_unstable();
        for i in off.into_iter().rev() {
            if i >= ev.triggers.len() {
                return Err(fail(format!("no trigger {i}")));
            }
            ev.triggers.remove(i);
        }
    }
    Ok(out.into_iter().map(|(m, e)| (m, e.write())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_reads() {
        let g = gates().unwrap();
        assert!(g.len() >= 16);
        for g in &g {
            assert!(
                !g.keep.is_empty() || !g.changes.is_empty() || (g.zone != 0 && g.events != 0),
                "{}",
                g.name
            );
        }
        // an entry of a text file belongs to one line
        let mut seen = BTreeMap::new();
        for l in lines().unwrap() {
            assert_eq!(
                seen.insert((l.archive, l.file, l.entry), l.id)
                    .unwrap_or(l.id),
                l.id,
                "{l:?}"
            );
        }
    }
}
