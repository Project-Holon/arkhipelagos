//! A map's people and triggers: the members of a/1/2/5.
//!
//! u32 size of the rows with the counts; four u8 counts (signs, people,
//! doors, triggers); their rows (20, 36, 20 and 22 bytes); then the scripts
//! run at map load: (kind u16, script u16, 0 u16) entries ended by a u16 0,
//! and the lists those entries point at (`arkh_script::zone`). The game
//! reads the load scripts from here, right after the rows.

const SIGN: usize = 20;
const PERSON: usize = 36;
const DOOR: usize = 20;
const TRIGGER: usize = 22;

pub struct Events {
    signs: Vec<u8>,
    pub people: Vec<[u16; PERSON / 2]>,
    doors: Vec<u8>,
    pub triggers: Vec<[u16; TRIGGER / 2]>,
    load: Vec<u8>,
}

fn u16s<const N: usize>(d: &[u8]) -> [u16; N] {
    std::array::from_fn(|i| u16::from_le_bytes([d[2 * i], d[2 * i + 1]]))
}

impl Events {
    pub fn parse(d: &[u8]) -> Result<Events, String> {
        if d.len() < 8 {
            return Err("an events member too short".into());
        }
        let size = u32::from_le_bytes([d[0], d[1], d[2], d[3]]) as usize;
        let n: [usize; 4] = std::array::from_fn(|i| d[4 + i] as usize);
        let rows = SIGN * n[0] + PERSON * n[1] + DOOR * n[2] + TRIGGER * n[3];
        // Some files count padding after the rows: none that is edited does.
        if size != rows + 4 || d.len() < size + 4 {
            return Err(format!("an events member of {size} bytes for {n:?}"));
        }
        let mut at = 8;
        let mut take = |len: usize| {
            at += len;
            &d[at - len..at]
        };
        Ok(Events {
            signs: take(SIGN * n[0]).to_vec(),
            people: take(PERSON * n[1]).chunks(PERSON).map(u16s).collect(),
            doors: take(DOOR * n[2]).to_vec(),
            triggers: take(TRIGGER * n[3]).chunks(TRIGGER).map(u16s).collect(),
            load: d[size + 4..].to_vec(),
        })
    }

    pub fn write(&self) -> Vec<u8> {
        let mut out = vec![0; 4];
        out.extend([
            (self.signs.len() / SIGN) as u8,
            self.people.len() as u8,
            (self.doors.len() / DOOR) as u8,
            self.triggers.len() as u8,
        ]);
        out.extend(&self.signs);
        out.extend(self.people.iter().flatten().flat_map(|v| v.to_le_bytes()));
        out.extend(&self.doors);
        out.extend(self.triggers.iter().flatten().flat_map(|v| v.to_le_bytes()));
        let size = (out.len() - 4) as u32;
        out[..4].copy_from_slice(&size.to_le_bytes());
        out.extend(&self.load);
        out
    }

    /// Run `script` at map load, in place of the game's own script of the
    /// same kind. A new entry goes in front: the offsets of the entries
    /// after it are relative and stay right.
    pub fn set_load(&mut self, kind: u16, script: u16) {
        let mut at = 0;
        while at + 6 <= self.load.len() {
            match u16::from_le_bytes([self.load[at], self.load[at + 1]]) {
                0 => break,
                k if k == kind => {
                    self.load[at + 2..at + 4].copy_from_slice(&script.to_le_bytes());
                    return;
                }
                _ => at += 6,
            }
        }
        let new = [kind, script, 0].into_iter().flat_map(u16::to_le_bytes);
        self.load.splice(0..0, new);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_what_it_read_and_adds_a_load_script() {
        let mut d = vec![0u8; 4];
        d.extend([0, 1, 0, 1]);
        d.extend((0..PERSON as u8 + TRIGGER as u8).collect::<Vec<_>>());
        let size = (d.len() - 4) as u32;
        d[..4].copy_from_slice(&size.to_le_bytes());
        d.extend([4, 0, 7, 0, 0, 0, 0, 0]);
        let mut e = Events::parse(&d).unwrap();
        assert_eq!(e.write(), d);
        e.set_load(4, 9);
        assert_eq!(e.load, [4, 0, 9, 0, 0, 0, 0, 0]);
        e.set_load(2, 3);
        assert_eq!(e.load, [2, 0, 3, 0, 0, 0, 4, 0, 9, 0, 0, 0, 0, 0]);
    }
}
