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
    /// Whether any of it is in view.
    seen: bool,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Where {
    Into(String),
    Before(String),
    After(String),
}

impl Where {
    fn target(&self) -> &str {
        match self {
            Where::Into(id) | Where::Before(id) | Where::After(id) => id,
        }
    }
}

/// The folder the server or folder `id` is in. `None` if it is not listed.
fn place_of<'a>(layout: &'a Layout, id: &str) -> Option<Option<&'a str>> {
    layout.items.iter().find_map(|item| match item {
        Item::Server(server) => (server == id).then_some(None),
        Item::Group(group) if group.id == id => Some(None),
        Item::Group(group) => {
            let inside = group.servers.iter().any(|server| server == id);
            inside.then_some(Some(group.id.as_str()))
        }
    })
}

/// What the mark showed last, by id: a drop goes there, and the mark with it,
/// for as long as the target is where it was.
#[derive(Debug)]
pub(super) struct Aimed {
    spot: Where,
    /// The folder the target was in.
    place: Option<String>,
}

impl Aimed {
    pub(super) fn new(layout: &Layout, spot: Where) -> Option<Aimed> {
        let place = place_of(layout, spot.target())?.map(str::to_string);
        Some(Aimed { spot, place })
    }

    /// `None` once the target is gone, or in another folder than it was.
    pub(super) fn spot(&self, layout: &Layout) -> Option<&Where> {
        let place = place_of(layout, self.spot.target())?;
        (place == self.place.as_deref()).then_some(&self.spot)
    }
}

/// What says where it would go.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Mark {
    /// Around the tile it would go into.
    Around(Bounds<Pixels>),
    /// The top left corner of the bar between two tiles.
    Bar(Point<Pixels>),
}

impl Mark {
    /// The box it is painted in.
    pub(super) fn bounds(self) -> Bounds<Pixels> {
        match self {
            Mark::Around(tile) => tile.dilate(size::DROP_GAP + size::DROP_LINE),
            Mark::Bar(at) => Bounds::new(at, extent(size::DROP_BAR.0, size::DROP_BAR.1)),
        }
    }
}

/// A tile dropped between 28% and 72% of the height of another goes into it.
const INTO: std::ops::RangeInclusive<f32> = 0.28..=0.72;

/// Above or below `tile`, by the half the mouse is in.
fn beside(tile: &Tile, part: f32) -> Where {
    match part >= 0.5 {
        true => Where::After(tile.id.clone()),
        false => Where::Before(tile.id.clone()),
    }
}

fn part_of(bounds: Bounds<Pixels>, y: Pixels) -> f32 {
    (y - bounds.top()) / bounds.size.height
}

fn into(tile: &Tile) -> Where {
    Where::Into(tile.id.clone())
}

/// The mark of `spot`, where what it names is drawn now.
pub(super) fn mark(blocks: &[Block], spot: &Where) -> Option<Mark> {
    let id = spot.target();
    let (tile, around) = blocks.iter().find_map(|block| {
        if block.tile.id == id {
            return Some((&block.tile, block.outer()));
        }
        let tile = block.inside.iter().find(|tile| tile.id == id)?;
        Some((tile, tile.bounds))
    })?;
    let x = around.center().x - size::DROP_BAR.0 / 2.;
    Some(match spot {
        Where::Into(_) => Mark::Around(tile.bounds),
        Where::Before(_) => Mark::Bar(point(x, around.top() - size::DROP_BAR_ABOVE)),
        Where::After(_) => Mark::Bar(point(x, around.bottom() + size::DROP_BAR_BELOW)),
    })
}

/// Where `held` goes if it is let go at the height `y`. Servers go into what
/// they are dropped in the middle of; there is no folder in a folder.
pub(super) fn aim(blocks: &[Block], held: &Held, y: Pixels) -> Option<Where> {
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
        let others = || block.inside.iter().filter(|tile| tile.id != held.id());
        let tile = std::iter::once(&block.tile)
            .chain(others().filter(|tile| tile.seen))
            .min_by(|a, b| from(a).total_cmp(&from(b)))?;
        let part = part_of(tile.bounds, y);
        return Some(if tile.id != block.tile.id || part < *INTO.start() {
            beside(tile, part)
        } else if INTO.contains(&part) {
            into(tile)
        } else {
            // Below the middle of the head: before the first of the others
            // that is in view.
            let first = others().find(|tile| tile.seen);
            first.map_or_else(|| into(tile), |first| Where::Before(first.id.clone()))
        });
    }
    let part = part_of(outer, y);
    Some(if server && block.open.is_none() && INTO.contains(&part) {
        into(&block.tile)
    } else {
        beside(&block.tile, part)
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
            seen: seen(&bounds),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_the_head_is_before_a_server_in_view_or_into_the_folder() {
        let tile = |id: &str, top: f32, seen| Tile {
            id: id.to_string(),
            bounds: Bounds::new(point(px(0.), px(top)), extent(px(48.), px(48.))),
            seen,
        };
        let held = Held::Server("b".to_string());
        let block = |first_seen| Block {
            tile: tile("g", 0., first_seen),
            open: Some(Bounds::new(
                point(px(0.), px(0.)),
                extent(px(48.), px(160.)),
            )),
            inside: vec![tile("a", 56., first_seen), tile("b", 112., true)],
        };
        let at = |first_seen| aim(&[block(first_seen)], &held, px(46.));
        assert_eq!(at(true), Some(Where::Before("a".to_string())));
        assert_eq!(at(false), Some(Where::Into("g".to_string())));
    }
}
