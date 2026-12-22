//! Docks in a tab's tiled panes (see `docs/DOCKS.md`).
//!
//! A dock is a strip along the left, right or bottom edge of the viewport (the tab minus its
//! bars) holding one or more docked panes, one after the other along the strip. Docking a pane
//! carves the strip out of the viewport: the panes inside the viewport are moved and resized to
//! fill the rest of it, keeping their proportions (and their percent sizes, which the layout
//! solver reads as shares of the space the fixed-size panes leave). Docked panes are fixed in
//! the dock's width (height for the bottom dock), and take the viewport's whole height (width)
//! between them.
//!
//! Docked panes count as part of the UI the viewport is offset from (as the bars are, see
//! `TiledPanes::non_selectable_pane_geoms_inside_viewport`), so the viewport ends where the docks
//! start: fullscreen covers the tab's panes but not the docks, floating panes are placed next to
//! them, and the next dock is carved out of what is left.

use super::TiledPanes;
use crate::panes::PaneId;
use crate::tab::Pane;
use zellij_utils::data::DockSide;
use zellij_utils::pane_size::{Dimension, PaneGeom, Viewport};

/// The fewest columns and rows a dock can have.
pub const MIN_DOCK_COLS: usize = 10;
pub const MIN_DOCK_ROWS: usize = 3;
/// The fewest columns and rows docks leave the tab's panes.
pub const MIN_CONTENT_COLS: usize = 20;
pub const MIN_CONTENT_ROWS: usize = 5;

/// A dock's size (columns of a left or right dock, rows of a bottom dock) made to fit a
/// viewport of `viewport_size` in that direction, or None if it has no room for one.
pub fn fit_dock_size(side: DockSide, size: usize, viewport_size: usize) -> Option<usize> {
    let (min_dock, min_content) = if side.is_vertical() {
        (MIN_DOCK_COLS, MIN_CONTENT_COLS)
    } else {
        (MIN_DOCK_ROWS, MIN_CONTENT_ROWS)
    };
    let max_dock = viewport_size.checked_sub(min_content)?;
    if max_dock < min_dock {
        return None;
    }
    Some(size.max(min_dock).min(max_dock))
}

/// A span along one axis: its start and length.
type Span = (usize, usize);

/// The span of `rect` along the axis a dock on `side` is carved across.
fn span_of(rect: &Viewport, side: DockSide) -> Span {
    if side.is_vertical() {
        (rect.x, rect.cols)
    } else {
        (rect.y, rect.rows)
    }
}

fn map_edge(edge: usize, from: Span, to: Span) -> usize {
    if from.1 == 0 {
        return to.0;
    }
    let offset = edge.saturating_sub(from.0) as f64 * to.1 as f64 / from.1 as f64;
    to.0 + offset.round() as usize
}

/// `geom` moved and resized from `from` to `to` along the axis of a dock on `side`, or None if
/// it would be left with no columns (rows).
fn rescale_geom(geom: &PaneGeom, side: DockSide, from: Span, to: Span) -> Option<PaneGeom> {
    let mut geom = *geom;
    let (start, dimension) = if side.is_vertical() {
        (&mut geom.x, &mut geom.cols)
    } else {
        (&mut geom.y, &mut geom.rows)
    };
    let new_start = map_edge(*start, from, to);
    let new_end = map_edge(*start + dimension.as_usize(), from, to);
    if new_end <= new_start && dimension.as_usize() > 0 {
        return None;
    }
    *start = new_start;
    let size = new_end - new_start;
    if dimension.is_fixed() {
        *dimension = Dimension::fixed(size);
    } else {
        dimension.set_inner(size);
    }
    Some(geom)
}

/// Rescales `geoms` (the ones inside `within`) from `from` to `to`: all of them or, if any
/// would be left with no room, none of them (returning false).
pub fn rescale_geoms(
    geoms: &mut [(PaneId, PaneGeom)],
    within: &Viewport,
    side: DockSide,
    from: Span,
    to: Span,
) -> bool {
    let mut rescaled = vec![];
    for (index, (_, geom)) in geoms.iter().enumerate() {
        if !geom_is_inside(within, geom) {
            continue;
        }
        match rescale_geom(geom, side, from, to) {
            Some(new_geom) => rescaled.push((index, new_geom)),
            None => return false,
        }
    }
    for (index, new_geom) in rescaled {
        geoms[index].1 = new_geom;
    }
    true
}

fn geom_is_inside(rect: &Viewport, geom: &PaneGeom) -> bool {
    geom.x >= rect.x
        && geom.y >= rect.y
        && geom.x + geom.cols.as_usize() <= rect.x + rect.cols
        && geom.y + geom.rows.as_usize() <= rect.y + rect.rows
}

/// Where a dock of `size` on `side` goes in `viewport`, and the spans the panes inside the
/// viewport are rescaled from and to to make room for it.
fn carving(viewport: &Viewport, side: DockSide, size: usize) -> (Viewport, Span, Span) {
    let from = span_of(viewport, side);
    let (strip, to) = match side {
        DockSide::Left => (
            Viewport {
                cols: size,
                ..*viewport
            },
            (viewport.x + size, viewport.cols - size),
        ),
        DockSide::Right => (
            Viewport {
                x: viewport.x + viewport.cols - size,
                cols: size,
                ..*viewport
            },
            (viewport.x, viewport.cols - size),
        ),
        DockSide::Bottom => (
            Viewport {
                y: viewport.y + viewport.rows - size,
                rows: size,
                ..*viewport
            },
            (viewport.y, viewport.rows - size),
        ),
    };
    (strip, from, to)
}

/// The region a dock's strip is given back to when it goes: the smallest rectangle around the
/// viewport and the strip (which takes in the docks carved after it across the strip's length,
/// so they grow with the rest), and the spans its panes are rescaled from and to.
fn uncarving(viewport: &Viewport, strip: &Viewport, side: DockSide) -> (Viewport, Span, Span) {
    let x = viewport.x.min(strip.x);
    let y = viewport.y.min(strip.y);
    let region = Viewport {
        x,
        y,
        cols: (viewport.x + viewport.cols).max(strip.x + strip.cols) - x,
        rows: (viewport.y + viewport.rows).max(strip.y + strip.rows) - y,
    };
    let to = span_of(&region, side);
    let from = match side {
        DockSide::Left => (strip.x + strip.cols, region.cols - strip.cols),
        DockSide::Right => (region.x, region.cols - strip.cols),
        DockSide::Bottom => (region.y, region.rows - strip.rows),
    };
    (region, from, to)
}

/// The tiled geometry of a tab without its docks (eg. to serialize it): `geoms` without the
/// docked panes and placeholders in `docked`, the rest grown back over their space. The docks
/// are given back in the reverse of `dock_order`, the order they were carved in.
pub fn geoms_without_docks(
    mut geoms: Vec<(PaneId, PaneGeom)>,
    docked: &[(PaneId, DockSide)],
    dock_order: &[DockSide],
    viewport: Viewport,
) -> Vec<(PaneId, PaneGeom)> {
    let mut viewport = viewport;
    let strips: Vec<(DockSide, Viewport)> = dock_order
        .iter()
        .rev()
        .filter_map(|side| {
            let members = geoms
                .iter()
                .filter(|(id, _)| docked.iter().any(|(d, s)| d == id && s == side))
                .map(|(_, geom)| geom);
            bounding_box(members).map(|strip| (*side, strip))
        })
        .collect();
    geoms.retain(|(id, _)| !docked.iter().any(|(d, _)| d == id));
    for (side, strip) in strips {
        let (region, from, to) = uncarving(&viewport, &strip, side);
        rescale_geoms(&mut geoms, &region, side, from, to);
        viewport = region;
    }
    geoms
}

fn bounding_box<'a>(geoms: impl Iterator<Item = &'a PaneGeom>) -> Option<Viewport> {
    let mut bbox: Option<(usize, usize, usize, usize)> = None;
    for geom in geoms {
        let (x0, y0) = (geom.x, geom.y);
        let (x1, y1) = (geom.x + geom.cols.as_usize(), geom.y + geom.rows.as_usize());
        bbox = Some(match bbox {
            None => (x0, y0, x1, y1),
            Some((a, b, c, d)) => (a.min(x0), b.min(y0), c.max(x1), d.max(y1)),
        });
    }
    bbox.map(|(x0, y0, x1, y1)| Viewport {
        x: x0,
        y: y0,
        cols: x1 - x0,
        rows: y1 - y0,
    })
}

/// Splits `strip` between `count` docked panes along its length: their geometries in order.
fn dock_member_geoms(strip: &Viewport, side: DockSide, shares: &[f64]) -> Vec<PaneGeom> {
    let length = if side.is_vertical() {
        strip.rows
    } else {
        strip.cols
    };
    let count = shares.len().max(1);
    let total: f64 = shares.iter().sum();
    let even = shares.is_empty() || total <= 0.0;
    // (where each member starts along the dock: by its share, the last ending where the dock does)
    let boundary = |index: usize| -> usize {
        if index >= count {
            return length;
        }
        if even {
            return length * index / count;
        }
        let before: f64 = shares[..index].iter().sum();
        ((length as f64) * before / total).round() as usize
    };
    (0..count)
        .map(|index| {
            let start = boundary(index).min(length);
            let end = boundary(index + 1).max(start).min(length);
            let mut geom = PaneGeom::default();
            let share = if even {
                100.0 / count as f64
            } else {
                100.0 * shares[index] / total
            };
            let mut along = Dimension::percent(share);
            along.set_inner(end - start);
            if side.is_vertical() {
                geom.x = strip.x;
                geom.y = strip.y + start;
                geom.cols = Dimension::fixed(strip.cols);
                geom.rows = along;
            } else {
                geom.x = strip.x + start;
                geom.y = strip.y;
                geom.rows = Dimension::fixed(strip.rows);
                geom.cols = along;
            }
            geom
        })
        .collect()
}

impl TiledPanes {
    /// The panes docked along `side` (placeholders included), in order along the dock.
    pub fn dock_pane_ids(&self, side: DockSide) -> Vec<PaneId> {
        let mut members: Vec<(usize, PaneId)> = self
            .panes
            .iter()
            .filter(|(_, pane)| pane.docked() == Some(side))
            .map(|(id, pane)| {
                let geom = pane.position_and_size();
                let along = if side.is_vertical() { geom.y } else { geom.x };
                (along, *id)
            })
            .collect();
        members.sort();
        members.into_iter().map(|(_, id)| id).collect()
    }
    /// Where the dock along `side` is, if there is one in this tab.
    pub fn dock_rect(&self, side: DockSide) -> Option<Viewport> {
        bounding_box(
            self.panes
                .values()
                .filter(|pane| pane.docked() == Some(side))
                .map(|pane| pane.position_and_size())
                .collect::<Vec<_>>()
                .iter(),
        )
    }
    /// The size of the dock along `side`: its columns (or rows, for the bottom dock).
    pub fn dock_size(&self, side: DockSide) -> Option<usize> {
        self.dock_rect(side).map(|rect| {
            if side.is_vertical() {
                rect.cols
            } else {
                rect.rows
            }
        })
    }
    /// The viewport with the docks in it: the area they were carved out of.
    pub fn viewport_with_docks(&self) -> Viewport {
        let viewport = *self.viewport.borrow();
        let rects: Vec<PaneGeom> = self
            .panes
            .values()
            .filter(|pane| pane.docked().is_some())
            .map(|pane| pane.position_and_size())
            .collect();
        if rects.is_empty() {
            return viewport;
        }
        let mut viewport_geom = PaneGeom::default();
        viewport_geom.x = viewport.x;
        viewport_geom.y = viewport.y;
        viewport_geom.cols.set_inner(viewport.cols);
        viewport_geom.rows.set_inner(viewport.rows);
        bounding_box(rects.iter().chain(std::iter::once(&viewport_geom))).unwrap_or(viewport)
    }
    pub fn has_docks(&self) -> bool {
        self.panes.values().any(|pane| pane.docked().is_some())
    }
    fn lay_out_dock(&mut self, side: DockSide, strip: &Viewport, ids: &[PaneId]) {
        // (by the shares the members were given, as long as each has one: a pane newly docked
        // there splits the dock evenly again)
        let shares: Vec<f64> = match ids
            .iter()
            .map(|id| self.dock_shares.get(id).copied())
            .collect::<Option<Vec<f64>>>()
        {
            Some(shares) => shares,
            None => {
                for id in ids {
                    self.dock_shares.remove(id);
                }
                vec![]
            },
        };
        let shares = if shares.is_empty() {
            vec![1.0; ids.len()]
        } else {
            shares
        };
        for (id, geom) in ids
            .iter()
            .zip(dock_member_geoms(strip, side, &shares).into_iter())
        {
            if let Some(pane) = self.panes.get_mut(id) {
                pane.set_geom(geom);
            }
        }
    }
    /// Moves and resizes the panes inside `within` from `from` to `to` (see `rescale_geoms`).
    fn rescale_panes(&mut self, within: &Viewport, side: DockSide, from: Span, to: Span) -> bool {
        let mut geoms: Vec<(PaneId, PaneGeom)> = self
            .panes
            .iter()
            .map(|(id, pane)| (*id, pane.position_and_size()))
            .collect();
        let before = geoms.clone();
        if !rescale_geoms(&mut geoms, within, side, from, to) {
            return false;
        }
        for ((id, geom), (_, old_geom)) in geoms.into_iter().zip(before.into_iter()) {
            if geom != old_geom {
                if let Some(pane) = self.panes.get_mut(&id) {
                    pane.set_geom(geom);
                }
            }
        }
        true
    }
    /// Docks `pane` along `side` (after the panes already docked there): carving a dock of
    /// `size` out of the viewport if there is none yet. Gives the pane back if there is no room.
    ///
    /// The caller is to offset the viewport again, and run the layout solver (see
    /// `Tab::after_dock_change`), the viewport being up to date before this is called.
    pub fn add_to_dock(
        &mut self,
        side: DockSide,
        size: usize,
        mut pane: Box<dyn Pane>,
    ) -> Result<(), Box<dyn Pane>> {
        let pane_id = pane.pid();
        pane.set_docked(Some(side));
        if let Some(strip) = self.dock_rect(side) {
            let mut ids = self.dock_pane_ids(side);
            ids.push(pane_id);
            self.add_pane_with_existing_geom(pane_id, pane);
            self.lay_out_dock(side, &strip, &ids);
            return Ok(());
        }
        let viewport = *self.viewport.borrow();
        let viewport_size = span_of(&viewport, side).1;
        let Some(size) = fit_dock_size(side, size, viewport_size) else {
            pane.set_docked(None);
            return Err(pane);
        };
        let (strip, from, to) = carving(&viewport, side, size);
        if !self.rescale_panes(&viewport, side, from, to) {
            pane.set_docked(None);
            return Err(pane);
        }
        self.dock_order.retain(|s| *s != side);
        self.dock_order.push(side);
        self.add_pane_with_existing_geom(pane_id, pane);
        self.lay_out_dock(side, &strip, &[pane_id]);
        // (the next dock is carved out of what this one leaves, until the caller offsets the
        // viewport again)
        let mut new_viewport = viewport;
        if side.is_vertical() {
            new_viewport.x = to.0;
            new_viewport.cols = to.1;
        } else {
            new_viewport.y = to.0;
            new_viewport.rows = to.1;
        }
        *self.viewport.borrow_mut() = new_viewport;
        Ok(())
    }
    /// Puts the panes docked along `side` in the order of `ids` (those not in it after them):
    /// false if that is their order already. The caller is to run the layout solver (see
    /// `Tab::after_dock_change`).
    pub fn set_dock_order(&mut self, side: DockSide, ids: &[PaneId]) -> bool {
        let Some(strip) = self.dock_rect(side) else {
            return false;
        };
        let current = self.dock_pane_ids(side);
        let mut order: Vec<PaneId> = ids
            .iter()
            .filter(|id| current.contains(id))
            .copied()
            .collect();
        let rest: Vec<PaneId> = current
            .iter()
            .filter(|id| !order.contains(id))
            .copied()
            .collect();
        order.extend(rest);
        if order == current {
            return false;
        }
        self.lay_out_dock(side, &strip, &order);
        true
    }
    /// Moves the border between the docked panes `boundary` and `boundary + 1` along `side`
    /// (counted along the dock) so that the second starts at `at` (a line, or a column for the
    /// bottom dock), each keeping a few rows (or columns). False if nothing changed.
    pub fn resize_dock_split(&mut self, side: DockSide, boundary: usize, at: usize) -> bool {
        const MIN_LENGTH: usize = 3;
        let Some(strip) = self.dock_rect(side) else {
            return false;
        };
        let ids = self.dock_pane_ids(side);
        if boundary + 1 >= ids.len() {
            return false;
        }
        let span = |pane: &Box<dyn Pane>| {
            if side.is_vertical() {
                (pane.y(), pane.rows())
            } else {
                (pane.x(), pane.cols())
            }
        };
        let mut lengths: Vec<usize> = ids
            .iter()
            .filter_map(|id| self.panes.get(id).map(|pane| span(pane).1))
            .collect();
        if lengths.len() != ids.len() {
            return false;
        }
        let Some((first_start, _)) = self.panes.get(&ids[boundary]).map(|pane| span(pane)) else {
            return false;
        };
        let pair = lengths[boundary] + lengths[boundary + 1];
        if pair < MIN_LENGTH * 2 {
            return false;
        }
        let first = at
            .saturating_sub(first_start)
            .clamp(MIN_LENGTH, pair - MIN_LENGTH);
        if first == lengths[boundary] {
            return false;
        }
        lengths[boundary] = first;
        lengths[boundary + 1] = pair - first;
        for (id, length) in ids.iter().zip(lengths.iter()) {
            self.dock_shares.insert(*id, *length as f64);
        }
        self.lay_out_dock(side, &strip, &ids);
        true
    }
    /// Takes a docked pane out of its dock, the other panes there taking its space, or the
    /// panes of the tab if it was the last. The caller is to offset the viewport again and run
    /// the layout solver (see `Tab::after_dock_change`).
    pub fn take_from_dock(&mut self, pane_id: PaneId) -> Option<Box<dyn Pane>> {
        let side = self.panes.get(&pane_id)?.docked()?;
        let strip = self.dock_rect(side)?;
        let mut pane = self.extract_pane(pane_id)?;
        self.dock_shares.remove(&pane_id);
        pane.set_docked(None);
        let rest = self.dock_pane_ids(side);
        if rest.is_empty() {
            self.uncarve(side, &strip);
        } else {
            self.lay_out_dock(side, &strip, &rest);
        }
        self.move_clients_out_of_pane(pane_id);
        Some(pane)
    }
    /// Changes the size of the dock along `side`: false if there is no room for that (or no
    /// such dock). The docks are taken out and put back, so the others keep their size: a pane
    /// there is no longer room for is given back.
    pub fn resize_dock(&mut self, side: DockSide, size: usize) -> (bool, Vec<Box<dyn Pane>>) {
        let Some(old_size) = self.dock_size(side) else {
            return (false, vec![]);
        };
        let mut docks = self.take_docks();
        let viewport = *self.viewport.borrow();
        // (the room the dock is carved out of: what the docks carved before it leave)
        let mut room = span_of(&viewport, side).1;
        for (dock_side, dock_size, _) in &docks {
            if *dock_side == side {
                break;
            }
            if dock_side.is_vertical() == side.is_vertical() {
                room = room.saturating_sub(*dock_size);
            }
        }
        let resized = match fit_dock_size(side, size, room) {
            Some(size) if size != old_size => {
                for (dock_side, dock_size, _) in docks.iter_mut() {
                    if *dock_side == side {
                        *dock_size = size;
                    }
                }
                true
            },
            _ => false,
        };
        let homeless = self.restore_docks(docks);
        (resized, homeless)
    }
    /// Swaps a docked pane with another (a placeholder for it, or it for its placeholder),
    /// which takes its place, its geometry and the clients focused on it.
    pub fn swap_docked_pane(
        &mut self,
        pane_id: PaneId,
        mut with_pane: Box<dyn Pane>,
    ) -> Result<Box<dyn Pane>, Box<dyn Pane>> {
        let Some(side) = self.panes.get(&pane_id).and_then(|pane| pane.docked()) else {
            return Err(with_pane);
        };
        with_pane.set_docked(Some(side));
        let new_pane_id = with_pane.pid();
        // (its share of the dock goes to the pane taking its place)
        if let Some(share) = self.dock_shares.remove(&pane_id) {
            self.dock_shares.insert(new_pane_id, share);
        }
        let replaced = self.replace_pane(pane_id, with_pane)?;
        if self
            .panes
            .get(&new_pane_id)
            .map(|pane| !pane.selectable())
            .unwrap_or(false)
        {
            self.move_clients_out_of_pane(new_pane_id);
        }
        Ok(replaced)
    }
    /// The docked panes and placeholders of this tab, with their side.
    pub fn docked_panes(&self) -> Vec<(PaneId, DockSide)> {
        self.panes
            .iter()
            .filter_map(|(id, pane)| pane.docked().map(|side| (*id, side)))
            .collect()
    }
    /// Takes all docks out of the tab, giving their space back to its panes (eg. to apply a
    /// layout to the panes): what was taken, for `restore_docks`.
    pub fn take_docks(&mut self) -> Vec<(DockSide, usize, Vec<Box<dyn Pane>>)> {
        let mut taken = vec![];
        for side in self.carving_order().into_iter().rev() {
            let Some(strip) = self.dock_rect(side) else {
                continue;
            };
            let ids = self.dock_pane_ids(side);
            let members: Vec<Box<dyn Pane>> =
                ids.iter().filter_map(|id| self.extract_pane(*id)).collect();
            for id in &ids {
                self.move_clients_out_of_pane(*id);
            }
            self.uncarve(side, &strip);
            taken.push((side, span_of(&strip, side).1, members));
        }
        // (in the order they were carved, for `restore_docks`)
        taken.reverse();
        taken
    }
    /// The sides of the docks in this tab, in the order they were carved.
    pub fn dock_order(&self) -> Vec<DockSide> {
        self.carving_order()
    }
    fn carving_order(&self) -> Vec<DockSide> {
        let mut order: Vec<DockSide> = self
            .dock_order
            .iter()
            .copied()
            .filter(|side| self.dock_rect(*side).is_some())
            .collect();
        // (any it has no record of last)
        for side in DockSide::ALL {
            if !order.contains(&side) && self.dock_rect(side).is_some() {
                order.push(side);
            }
        }
        order
    }
    /// Gives the space of the (now empty) dock `strip` along `side` back to the tab's panes.
    fn uncarve(&mut self, side: DockSide, strip: &Viewport) {
        let viewport = *self.viewport.borrow();
        let (region, from, to) = uncarving(&viewport, strip, side);
        self.rescale_panes(&region, side, from, to);
        *self.viewport.borrow_mut() = region;
        self.dock_order.retain(|s| *s != side);
    }
    /// Puts back docks `take_docks` took, after the caller has offset the viewport again. A
    /// pane there is no longer room for is given back.
    pub fn restore_docks(
        &mut self,
        docks: Vec<(DockSide, usize, Vec<Box<dyn Pane>>)>,
    ) -> Vec<Box<dyn Pane>> {
        let mut homeless = vec![];
        for (side, size, members) in docks {
            for pane in members {
                if let Err(pane) = self.add_to_dock(side, size, pane) {
                    homeless.push(pane);
                }
            }
        }
        homeless
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geom(x: usize, y: usize, cols: usize, rows: usize) -> PaneGeom {
        let mut geom = PaneGeom::default();
        geom.x = x;
        geom.y = y;
        geom.cols.set_inner(cols);
        geom.rows.set_inner(rows);
        geom
    }

    fn rects(geoms: &[(PaneId, PaneGeom)]) -> Vec<(usize, usize, usize, usize)> {
        geoms
            .iter()
            .map(|(_, g)| (g.x, g.y, g.cols.as_usize(), g.rows.as_usize()))
            .collect()
    }

    #[test]
    fn a_right_dock_is_carved_out_of_the_viewport_and_given_back() {
        // two panes side by side between a top and a bottom bar
        let viewport = Viewport {
            x: 0,
            y: 1,
            cols: 100,
            rows: 20,
        };
        let mut geoms = vec![
            (PaneId::Terminal(1), geom(0, 1, 50, 20)),
            (PaneId::Terminal(2), geom(50, 1, 50, 20)),
            (PaneId::Plugin(1), geom(0, 0, 100, 1)),
        ];
        let (strip, from, to) = carving(&viewport, DockSide::Right, 40);
        assert_eq!(
            strip,
            Viewport {
                x: 60,
                y: 1,
                cols: 40,
                rows: 20
            }
        );
        assert!(rescale_geoms(
            &mut geoms,
            &viewport,
            DockSide::Right,
            from,
            to
        ));
        assert_eq!(
            rects(&geoms),
            vec![(0, 1, 30, 20), (30, 1, 30, 20), (0, 0, 100, 1)],
            "the panes share what is left, the bar is untouched"
        );
        let new_viewport = Viewport {
            cols: 60,
            ..viewport
        };
        let (region, from, to) = uncarving(&new_viewport, &strip, DockSide::Right);
        assert_eq!(region, viewport);
        assert!(rescale_geoms(
            &mut geoms,
            &region,
            DockSide::Right,
            from,
            to
        ));
        assert_eq!(
            rects(&geoms),
            vec![(0, 1, 50, 20), (50, 1, 50, 20), (0, 0, 100, 1)]
        );
    }

    #[test]
    fn a_tab_without_its_docks_has_its_panes_back_where_they_were() {
        // a left dock carved first, then a bottom one out of what was left
        let geoms = vec![
            (PaneId::Terminal(1), geom(20, 0, 80, 25)),
            (PaneId::Terminal(9), geom(0, 0, 20, 30)),
            (PaneId::Terminal(8), geom(20, 25, 80, 5)),
        ];
        let docked = [
            (PaneId::Terminal(9), DockSide::Left),
            (PaneId::Terminal(8), DockSide::Bottom),
        ];
        let viewport = Viewport {
            x: 20,
            y: 0,
            cols: 80,
            rows: 25,
        };
        let without = geoms_without_docks(
            geoms,
            &docked,
            &[DockSide::Left, DockSide::Bottom],
            viewport,
        );
        assert_eq!(rects(&without), vec![(0, 0, 100, 30)]);
    }

    #[test]
    fn a_dock_is_no_bigger_than_the_tab_has_room_for() {
        assert_eq!(fit_dock_size(DockSide::Right, 40, 100), Some(40));
        assert_eq!(fit_dock_size(DockSide::Right, 95, 100), Some(80));
        assert_eq!(fit_dock_size(DockSide::Right, 2, 100), Some(MIN_DOCK_COLS));
        assert_eq!(fit_dock_size(DockSide::Right, 40, 25), None);
        assert_eq!(fit_dock_size(DockSide::Bottom, 10, 30), Some(10));
    }
}
