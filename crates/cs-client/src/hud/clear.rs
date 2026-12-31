//! The original's text kept clear of what the engine draws in place of the original's elements
//! ([`HudEngine::text_boxes`](super::HudEngine::text_boxes), elements always in place: nothing
//! that comes and goes, like a kill feed, for the text not to jump with it) and, with those
//! there, one text of another: what crosses one, or lies on another text, moves to the nearest
//! free place beside it and stays there while it lasts (not in the original, whose text has
//! nothing of the engine's to cross, and which draws two texts a server puts at nearly one place
//! over each other). Of a panel to be read for a few seconds
//! ([`HudEngine::passing_boxes`](super::HudEngine::passing_boxes)) it steps aside meanwhile.

/// The room left between a moved text and what it keeps clear of, pixels.
const GAP: i32 = 4;

/// What shows at one place the server puts text at: the lines (`x y w h`, where it puts them)
/// of every message there, and how far they were moved when last laid out.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Spot {
    pub(super) lines: Vec<[i32; 4]>,
    pub(super) kept: Option<[i32; 2]>,
}

/// Where the texts go ([`lay_out`], [`step_aside`]) and what that was worked out from: worked
/// out anew only when some of it is another than in the last frame.
#[derive(Debug, Default)]
pub(super) struct Layout {
    spots: Vec<Spot>,
    boxes: Vec<[i32; 4]>,
    passing: Vec<[i32; 4]>,
    screen: (i32, i32),
    /// How far each spot moves, to be kept there, and how far it shows moved for now.
    pub(super) moves: Vec<[i32; 2]>,
    pub(super) aside: Vec<[i32; 2]>,
}

impl Layout {
    pub(super) fn update(&mut self, spots: Vec<Spot>, boxes: Vec<[i32; 4]>, passing: Vec<[i32; 4]>, screen: (i32, i32)) {
        if self.spots == spots && self.boxes == boxes && self.passing == passing && self.screen == screen {
            return;
        }
        let moves = lay_out(&spots, &boxes, screen);
        let aside = step_aside(&spots, moves.clone(), &boxes, &passing, screen);
        *self = Layout { spots, boxes, passing, screen, moves, aside };
    }
}

fn crosses(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn moved([x, y, w, h]: [i32; 4], [dx, dy]: [i32; 2]) -> [i32; 4] {
    [x + dx, y + dy, w, h]
}

/// The box (`x y w h`) around `lines`; `None` for none.
fn bounds(lines: &[[i32; 4]]) -> Option<[i32; 4]> {
    let left = lines.iter().map(|l| l[0]).min()?;
    let top = lines.iter().map(|l| l[1]).min()?;
    let right = lines.iter().map(|l| l[0] + l[2]).max()?;
    let bottom = lines.iter().map(|l| l[1] + l[3]).max()?;
    Some([left, top, right - left, bottom - top])
}

/// Whether `lines` moved by `by` cross none of `obstacles`, and, moved at all, are on the
/// `screen` (`w h`).
fn free(lines: &[[i32; 4]], by: [i32; 2], obstacles: &[[i32; 4]], (sw, sh): (i32, i32)) -> bool {
    let seen = |[x, y, w, h]: [i32; 4]| by == [0, 0] || (x >= 0 && y >= 0 && x + w <= sw && y + h <= sh);
    lines.iter().map(|&l| moved(l, by)).all(|l| seen(l) && !obstacles.iter().any(|&o| crosses(l, o)))
}

/// How far `lines` (`x y w h` each) move to be clear of `obstacles` on a `screen` (`w h`): not
/// at all when they cross none; else to the free place nearest to theirs with each side of them
/// where it was or [`GAP`] off an obstacle's side; not at all when there is no such place.
pub(super) fn clear_of(lines: &[[i32; 4]], obstacles: &[[i32; 4]], screen: (i32, i32)) -> [i32; 2] {
    let Some([x, y, w, h]) = bounds(lines).filter(|_| !free(lines, [0, 0], obstacles, screen)) else { return [0, 0] };
    let xs: Vec<i32> = std::iter::once(0).chain(obstacles.iter().flat_map(|o| [o[0] - GAP - w - x, o[0] + o[2] + GAP - x])).collect();
    let ys: Vec<i32> = std::iter::once(0).chain(obstacles.iter().flat_map(|o| [o[1] - GAP - h - y, o[1] + o[3] + GAP - y])).collect();
    xs.iter()
        .flat_map(|&dx| ys.iter().map(move |&dy| [dx, dy]))
        .filter(|&by| free(lines, by, obstacles, screen))
        .min_by_key(|&[dx, dy]| i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy))
        .unwrap_or([0, 0])
}

/// How far each of `spots` moves, in drawing order: none without `boxes` (the original's HUD,
/// its text where the server put it). One laid out before stays as it moved then, whatever its
/// text is now, while that crosses no box and none of the others staying; of the rest, one free
/// where the server put it stays there, and the others, in order, go clear of the boxes and of
/// every text laid out before them ([`clear_of`]): no two land on each other, and none jumps
/// when another comes or goes.
pub(super) fn lay_out(spots: &[Spot], boxes: &[[i32; 4]], screen: (i32, i32)) -> Vec<[i32; 2]> {
    let mut moves = vec![[0, 0]; spots.len()];
    if boxes.is_empty() {
        return moves;
    }
    type Place<'a> = &'a dyn Fn(&Spot, &[[i32; 4]]) -> Option<[i32; 2]>;
    let mut taken = boxes.to_vec();
    let mut left: Vec<usize> = (0..spots.len()).collect();
    let places: [Place; 3] = [
        &|s, taken| s.kept.filter(|&by| free(&s.lines, by, taken, screen)),
        &|s, taken| free(&s.lines, [0, 0], taken, screen).then_some([0, 0]),
        &|s, taken| Some(clear_of(&s.lines, taken, screen)),
    ];
    for place in places {
        left.retain(|&k| {
            let Some(by) = place(&spots[k], &taken) else { return true };
            moves[k] = by;
            taken.extend(spots[k].lines.iter().map(|&l| moved(l, by)));
            false
        });
    }
    moves
}

/// Where `spots` moved by `moves` ([`lay_out`]) show while `passing` boxes do: those crossing
/// one as far off as takes them clear of it, of `boxes` and of every other text, the rest
/// where they are. (Not kept: they come back as it goes.)
pub(super) fn step_aside(spots: &[Spot], mut moves: Vec<[i32; 2]>, boxes: &[[i32; 4]], passing: &[[i32; 4]], screen: (i32, i32)) -> Vec<[i32; 2]> {
    let lines = |k: usize, by: [i32; 2]| -> Vec<[i32; 4]> { spots[k].lines.iter().map(|&l| moved(l, by)).collect() };
    let (under, clear): (Vec<usize>, Vec<usize>) = (0..spots.len()).partition(|&k| lines(k, moves[k]).iter().any(|&l| passing.iter().any(|&p| crosses(l, p))));
    if under.is_empty() {
        return moves;
    }
    let mut taken: Vec<[i32; 4]> = boxes.iter().chain(passing).copied().chain(clear.into_iter().flat_map(|k| lines(k, moves[k]))).collect();
    for k in under {
        let [dx, dy] = clear_of(&lines(k, moves[k]), &taken, screen);
        moves[k] = [moves[k][0] + dx, moves[k][1] + dy];
        taken.extend(lines(k, moves[k]));
    }
    moves
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (i32, i32) = (1920, 1080);
    const RADAR: [i32; 4] = [0, 0, 300, 300];

    fn spot(lines: &[[i32; 4]]) -> Spot {
        Spot { lines: lines.to_vec(), kept: None }
    }

    /// The first lines of `spots` where they are laid out.
    fn placed(spots: &[Spot], boxes: &[[i32; 4]]) -> Vec<[i32; 4]> {
        spots.iter().zip(lay_out(spots, boxes, SCREEN)).map(|(s, by)| moved(s.lines[0], by)).collect()
    }

    #[test]
    fn a_text_moves_to_the_nearest_side_of_what_it_crosses() {
        let to = |text: [i32; 4], boxes: &[[i32; 4]]| moved(text, clear_of(&[text], boxes, SCREEN))[..2].to_vec();
        // A radar at the top left: lines across its lower part go just under it.
        assert_eq!(to([20, 220, 200, 100], &[RADAR]), [20, 304]);
        // A bar at the bottom: lines over its top go just above it.
        let bar = [600, 1000, 700, 80];
        assert_eq!(to([700, 980, 300, 40], &[bar]), [700, 956]);
        // A narrow box crossed at its side: the text steps aside rather than far down.
        assert_eq!(to([280, 100, 200, 40], &[[0, 0, 300, 600]]), [304, 100]);
        // Untouched where it crosses nothing.
        assert_eq!(to([400, 220, 200, 100], &[RADAR, bar]), [400, 220]);
    }

    #[test]
    fn texts_moved_off_one_box_stack_and_keep_off_those_left_in_place() {
        let texts = [spot(&[[20, 200, 200, 40]]), spot(&[[20, 250, 200, 40]]), spot(&[[20, 306, 200, 40]]), spot(&[[600, 500, 200, 40]])];
        let at = placed(&texts, &[RADAR]);
        assert_eq!((at[2], at[3]), (texts[2].lines[0], texts[3].lines[0]), "crossing nothing, they stay where the server put them");
        assert!(at.iter().all(|&t| !crosses(t, RADAR)));
        assert!((0..4).all(|a| (0..a).all(|b| !crosses(at[a], at[b]))), "{at:?}");
    }

    #[test]
    fn a_text_steps_aside_of_a_passing_panel_and_only_meanwhile() {
        // A bar at the bottom, a panel over it, a text the panel comes over and one above.
        let (bar, panel) = ([730, 1000, 460, 80], [680, 800, 560, 140]);
        let texts = [spot(&[[810, 905, 300, 30], [810, 940, 300, 30]]), spot(&[[810, 780, 300, 18]])];
        let moves = lay_out(&texts, &[bar], SCREEN);
        assert_eq!(moves, [[0, 0]; 2]);
        let aside = step_aside(&texts, moves.clone(), &[bar], &[panel], SCREEN);
        assert_eq!(aside, [[0, 776 - 65 - 905], [0, 0]], "over the panel and the text already there");
        assert_eq!(step_aside(&texts, moves.clone(), &[bar], &[], SCREEN), moves);
    }

    #[test]
    fn two_texts_a_server_puts_on_each_other_come_apart() {
        // A line, and two lines 1% of the screen to its right: the second text goes under the
        // first.
        let texts = [spot(&[[288, 0, 320, 24]]), spot(&[[307, 0, 380, 24], [307, 24, 140, 24]])];
        assert_eq!(lay_out(&texts, &[[0, 0, 280, 300]], SCREEN), [[0, 0], [0, 28]]);
        // The original's HUD: as the server put them.
        assert_eq!(lay_out(&texts, &[], SCREEN), [[0, 0], [0, 0]]);
        // Two texts of one block, each on the lines the other leaves blank (a server's way to
        // two colours), are not on each other.
        let texts = [spot(&[[600, 100, 300, 24], [600, 148, 300, 24]]), spot(&[[600, 124, 300, 24]])];
        assert_eq!(lay_out(&texts, &[RADAR], SCREEN), [[0, 0], [0, 0]]);
    }

    #[test]
    fn a_moved_text_stays_put_as_another_goes_and_as_it_changes() {
        // Two moved off the radar stack under it; when the first runs out, the second keeps its
        // place rather than rising into the first's, also with other words.
        let texts = [spot(&[[20, 200, 200, 40]]), spot(&[[20, 250, 200, 40]])];
        let moves = lay_out(&texts, &[RADAR], SCREEN);
        let kept = Spot { lines: vec![[20, 250, 260, 40]], kept: Some(moves[1]) };
        assert_eq!(lay_out(std::slice::from_ref(&kept), &[RADAR], SCREEN), [moves[1]]);
        // The first, come again, goes where it was.
        assert_eq!(lay_out(&[texts[0].clone(), kept], &[RADAR], SCREEN), moves);
        // Grown into the radar where it was moved to, or off a smaller screen: laid out anew.
        let grown = Spot { lines: vec![[20, 200, 200, 90]], kept: Some([0, 60]) };
        assert_eq!(lay_out(&[grown], &[RADAR], SCREEN), [[0, 104]]);
        let off = Spot { lines: vec![[20, 100, 200, 40]], kept: Some([0, 400]) };
        assert_eq!(lay_out(&[off], &[RADAR], (640, 480)), [[0, 204]]);
    }
}
