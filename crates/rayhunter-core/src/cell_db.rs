//! Bounded cell database: tracks observed cells (PCI/PLMN/TAC/ARFCN) and
//! per-cell statistics. Fully static, heap-free.

use crate::event::CellIdentity;

/// Maximum distinct cells tracked at once (bounded memory).
pub const MAX_CELLS: usize = 32;

/// One observed-cell record.
#[derive(Debug, Clone, Copy, Default)]
pub struct CellRecord {
    pub identity: CellIdentity,
    /// Times this cell was re-observed (broadcast decodes).
    pub observations: u32,
    /// First-seen counter value (event sequence).
    pub first_seen: u32,
    pub last_seen: u32,
}

/// Fixed-capacity cell database, evict-by-oldest when full.
pub struct CellDb {
    cells: [CellRecord; MAX_CELLS],
    len: usize,
    /// Clock incremented per event fed.
    tick: u32,
}

impl CellRecord {
    const EMPTY: CellRecord = CellRecord {
        identity: CellIdentity {
            pci: 0,
            cell_id: None,
            plmn: None,
            tac: None,
            arfcn: 0,
            band: None,
            sib_count: 0,
            lte_priority: None,
            legacy_priority: None,
        },
        observations: 0,
        first_seen: 0,
        last_seen: 0,
    };
}

impl CellDb {
    pub const fn new() -> Self {
        Self {
            cells: [CellRecord::EMPTY; MAX_CELLS],
            len: 0,
            tick: 0,
        }
    }

    /// Record a cell observation. Returns the storage index.
    pub fn observe(&mut self, id: CellIdentity) -> usize {
        self.tick += 1;
        if let Some(idx) = self.cells[..self.len]
            .iter()
            .position(|c| c.identity.pci == id.pci && c.identity.arfcn == id.arfcn)
        {
            let slot = &mut self.cells[idx];
            slot.observations += 1;
            slot.last_seen = self.tick;
            // Refresh fields that may have been decoded later.
            if id.cell_id.is_some() {
                slot.identity.cell_id = id.cell_id;
            }
            if id.plmn.is_some() {
                slot.identity.plmn = id.plmn;
            }
            if id.tac.is_some() {
                slot.identity.tac = id.tac;
            }
            if id.sib_count > 0 {
                slot.identity.sib_count = id.sib_count;
            }
            idx
        } else if self.len < MAX_CELLS {
            self.cells[self.len] = CellRecord {
                identity: id,
                observations: 1,
                first_seen: self.tick,
                last_seen: self.tick,
            };
            self.len += 1;
            self.len - 1
        } else {
            // Evict the stalest.
            let idx = self
                .cells
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.last_seen)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.cells[idx] = CellRecord {
                identity: id,
                observations: 1,
                first_seen: self.tick,
                last_seen: self.tick,
            };
            idx
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, idx: usize) -> Option<&CellRecord> {
        self.cells.get(idx).filter(|_| idx < self.len)
    }

    pub fn iter(&self) -> impl Iterator<Item = &CellRecord> {
        self.cells[..self.len].iter()
    }
}

impl Default for CellDb {
    fn default() -> Self {
        Self::new()
    }
}
