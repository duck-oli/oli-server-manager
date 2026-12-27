//! Where a dragged one would go, reckoned from where the tiles of the row were
//! drawn.

use gpui_kit::{Bounds, Pixels, Point, point, px, size as extent};
use mcsm_core::layout::{Item, Layout, LayoutChange, Spot};
use mcsm_ui::tokens::size;

use super::{Drawn, Held};

/// A tile and where it is.
#[derive(Debug, Clone)]
struct Tile {
    id: String,
    bounds: Bounds<Pixels>,
}

/// One thing of the row: a server, a closed folder, or an open folder with
/// what is in it.
#[derive(Debug, Clone)]
pub(super) struct Block {
    tile: Tile,
    /// The whole of an open folder.
    open: Option<Bounds<Pixels>>,
    inside: Vec<Tile>,
}

impl Block {
    fn outer(&self) -> Bounds<Pixels> {
        self.open.unwrap_or(self.tile.bounds)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Aim {
    pub(super) spot: Where,
    pub(super) mark: Mark,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Where {
    Into(String),
    Before(String),
    After(String),
}

/// What says where it would go.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Mark {
    /// Around the tile it would go into.
    Around(Bounds<Pixels>),
    /// The top left corner of the bar between two tiles.
    Bar(Point<Pixels>),
}

/// A tile dropped between 28% and 72% of the height of another goes into it.
const INTO: std::ops::RangeInclusive<f32> = 0.28..=0.72;

/// Above or below `tile`, by the half the mouse is in, with the bar beside
/// `around`.
fn beside(tile: &Tile, around: Bounds<Pixels>, part: f32) -> Aim {
    let after = part >= 0.5;
    let y = if after {
        around.bottom() + size::DROP_BAR_BELOW
    } else {
        around.top() - size::DROP_BAR_ABOVE
    };
    let x = around.center().x - size::DROP_BAR.0 / 2.;
    Aim {
        spot: match after {
            true => Where::After(tile.id.clone()),
            false => Where::Before(tile.id.clone()),
        },
        mark: Mark::Bar(point(x, y)),
    }
}

fn part_of(bounds: Bounds<Pixels>, y: Pixels) -> f32 {
    (y - bounds.top()) / bounds.size.height
}

fn into(tile: &Tile) -> Aim {
    Aim {
        spot: Where::Into(tile.id.clone()),
        mark: Mark::Around(tile.bounds),
    }
}

/// Where `held` goes if it is let go at the height `y`. Servers go into what
/// they are dropped in the middle of; there is no folder in a folder.
pub(super) fn aim(blocks: &[Block], held: &Held, y: Pixels) -> Option<Aim> {
    let server = matches!(held, Held::Server(_));
    let away = |bounds: Bounds<Pixels>| (bounds.top() - y).max(y - bounds.bottom()).max(px(0.));
    let block = blocks
        .iter()
        .filter(|block| block.tile.id != held.id())
        .min_by(|a, b| f32::from(away(a.outer())).total_cmp(&f32::from(away(b.outer()))))?;
    let outer = block.outer();
    if server && block.open.is_some() && away(outer) == px(0.) {
        // Within an open folder a server goes by the tiles in it.
        let from = |tile: &Tile| f32::from((tile.bounds.center().y - y).abs());
        let inside = block.inside.iter().filter(|tile| tile.id != held.id());
        let tile = std::iter::once(&block.tile)
            .chain(inside)
            .min_by(|a, b| from(a).total_cmp(&from(b)))?;
        let part = part_of(tile.bounds, y);
        return Some(if tile.id != block.tile.id {
            beside(tile, tile.bounds, part)
        } else if INTO.contains(&part) {
            into(tile)
        } else {
            beside(tile, outer, part)
        });
    }
    let part = part_of(outer, y);
    Some(if server && block.open.is_none() && INTO.contains(&part) {
        into(&block.tile)
    } else {
        beside(&block.tile, outer, part)
    })
}

/// The change that takes `held` to where it is aimed.
pub(super) fn dropped(held: &Held, spot: Where) -> LayoutChange {
    let id = held.id().to_string();
    let to = match spot {
        Where::Into(target) => Spot::into(target),
        Where::Before(target) => Spot::Before(target),
        Where::After(target) => Spot::After(target),
    };
    LayoutChange::Move { id, to }
}

/// The square of the tile in a row, and that of the head of an open folder.
pub(super) fn square(row: Bounds<Pixels>) -> Bounds<Pixels> {
    let left = row.center().x - size::SERVER_TILE / 2.;
    Bounds::new(
        point(left, row.top()),
        extent(size::SERVER_TILE, row.size.height),
    )
}

/// Of what is in view.
pub(super) fn blocks(layout: &Layout, drawn: &Drawn, view: Bounds<Pixels>) -> Vec<Block> {
    let seen =
        |bounds: &Bounds<Pixels>| bounds.bottom() > view.top() && bounds.top() < view.bottom();
    let tile = |id: &str| {
        let bounds = square(*drawn.rows.get(id)?);
        Some(Tile {
            id: id.to_string(),
            bounds,
        })
    };
    let block = |item: &Item| match item {
        Item::Server(id) => Some(Block {
            tile: tile(id)?,
            open: None,
            inside: Vec::new(),
        }),
        Item::Group(group) => {
            let open = group.open.then(|| drawn.folders.get(&group.id).copied());
            Some(Block {
                tile: tile(&group.id)?,
                open: open.flatten(),
                inside: (group.servers.iter())
                    .filter(|_| group.open)
                    .filter_map(|id| tile(id))
                    .filter(|tile| seen(&tile.bounds))
                    .collect(),
            })
        }
    };
    let blocks = layout.items.iter().filter_map(block);
    blocks.filter(|block| seen(&block.outer())).collect()
}

/// One step with the keyboard: past a closed folder, into an open one, and out
/// of the one it is in at its end.
pub(super) fn one_step(layout: &Layout, held: &Held, up: bool) -> Option<LayoutChange> {
    let id = held.id();
    let to = |target: &str| match up {
        true => Where::Before(target.to_string()),
        false => Where::After(target.to_string()),
    };
    for (at, item) in layout.items.iter().enumerate() {
        let here = match item {
            Item::Server(server) => server == id,
            Item::Group(group) if group.id == id => true,
            Item::Group(group) => {
                let Some(place) = group.servers.iter().position(|server| server == id) else {
                    continue;
                };
                let next = match up {
                    true => place.checked_sub(1),
                    false => Some(place + 1),
                };
                let next = next.and_then(|next| group.servers.get(next));
                let spot = to(next.unwrap_or(&group.id));
                return Some(dropped(held, spot));
            }
        };
        if !here {
            continue;
        }
        let next = match up {
            true => at.checked_sub(1),
            false => Some(at + 1),
        };
        let server = matches!(held, Held::Server(_));
        let spot = match next.and_then(|next| layout.items.get(next))? {
            Item::Server(other) => to(other),
            Item::Group(group) if server && group.open => match up {
                true => Where::After(group.servers.last()?.clone()),
                false => Where::Before(group.servers.first()?.clone()),
            },
            Item::Group(group) => to(&group.id),
        };
        return Some(dropped(held, spot));
    }
    None
}
