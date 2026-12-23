//! Pure-Rust NPC movement, line-of-sight, and A* waypoint-following AI.

use crate::isometric::{
    direction_between, find_path_world, half_tile_to_world, world_to_half_tile, CollisionGrid,
};

#[derive(Clone, Debug, Default)]
pub struct NpcWalkTracker {
    pub leg_key: u64,
    pub using_path: bool,
    pub path: Vec<(i32, i32)>,
    pub path_idx: usize,
    pub is_partial: bool,
    pub stall: u32,
    pub steps: u32,
    pub max_steps: u32,
    pub repaths: u32,
    pub retries: u32,
}

impl NpcWalkTracker {
    pub fn reset(&mut self) {
        self.leg_key = 0;
        self.using_path = false;
        self.path.clear();
        self.path_idx = 0;
        self.is_partial = false;
        self.stall = 0;
        self.steps = 0;
        self.max_steps = 0;
        self.repaths = 0;
        self.retries = 0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NpcWalkOutcome {
    Moved { x: i32, y: i32, dir: u8 },
    Done { x: i32, y: i32 },
    Stalled { dir: u8 },
}

#[inline]
pub fn is_world_blocked(grid: &CollisionGrid, px: i32, py: i32) -> bool {
    let (x, y, h) = world_to_half_tile(px, py);
    grid.is_blocked(x, y, h)
}

/// Exact line-of-sight check between `(x0, y0)` and `(x1, y1)` including 0-width
/// isometric diagonal corner-pinch detection.
pub fn is_line_of_sight_clear(grid: &CollisionGrid, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
    let dx = (x1 - x0) as f64;
    let dy = (y1 - y0) as f64;
    let d = dx.hypot(dy);
    if d <= 0.0 {
        return true;
    }
    let samples = d.ceil().max(2.0) as i32;
    for i in 1..=samples {
        let t = (i as f64) / (samples as f64);
        let px = ((x0 as f64) + dx * t).round() as i32;
        let py = ((y0 as f64) + dy * t).round() as i32;
        if is_world_blocked(grid, px, py) {
            return false;
        }
        if i < samples {
            if is_world_blocked(grid, px - 2, py) && is_world_blocked(grid, px + 2, py) {
                return false;
            }
            if is_world_blocked(grid, px, py - 2) && is_world_blocked(grid, px, py + 2) {
                return false;
            }
        }
    }
    true
}

fn compute_path_state(
    grid: &CollisionGrid,
    tracker: &mut NpcWalkTracker,
    sx: i32,
    sy: i32,
    gx: i32,
    gy: i32,
    step_spd: i32,
) -> (Vec<(i32, i32)>, bool) {
    let path = find_path_world(grid, sx, sy, gx, gy, 16384);
    if path.is_empty() {
        return (path, true);
    }
    let last_wp = *path.last().unwrap();
    let end_dist = ((last_wp.0 - gx) as f64).hypot((last_wp.1 - gy) as f64);
    let goal_blocked = is_world_blocked(grid, gx, gy);
    let spd = step_spd.max(1) as u32;
    let per_wp = (18 + spd - 1) / spd + 1;
    let path_budget = (tracker.steps + (path.len() as u32) * per_wp + 64).min(4096);
    tracker.max_steps = tracker.max_steps.max(path_budget);
    let is_partial = if goal_blocked {
        end_dist > 24.0
    } else {
        end_dist > 1.0
    };
    (path, is_partial)
}

#[inline]
fn get_max_walk_steps(tracker: &NpcWalkTracker) -> u32 {
    if tracker.max_steps > 0 {
        tracker.max_steps
    } else {
        1024
    }
}

fn finish_walk(
    grid: &CollisionGrid,
    tracker: &mut NpcWalkTracker,
    cur_x: i32,
    cur_y: i32,
    gx: i32,
    gy: i32,
    is_solid: bool,
    snap_to_goal: bool,
) -> NpcWalkOutcome {
    let (fx, fy) = if snap_to_goal && (!is_solid || !is_world_blocked(grid, gx, gy)) {
        (gx, gy)
    } else {
        (cur_x, cur_y)
    };
    tracker.reset();
    NpcWalkOutcome::Done { x: fx, y: fy }
}

fn record_move(
    grid: &CollisionGrid,
    tracker: &mut NpcWalkTracker,
    nx: i32,
    ny: i32,
    dir: u8,
    gx: i32,
    gy: i32,
    is_solid: bool,
) -> NpcWalkOutcome {
    tracker.stall = 0;
    tracker.steps += 1;
    if tracker.steps >= get_max_walk_steps(tracker) {
        return finish_walk(grid, tracker, nx, ny, gx, gy, is_solid, false);
    }
    NpcWalkOutcome::Moved { x: nx, y: ny, dir }
}

fn follow_waypoints(
    grid: &CollisionGrid,
    tracker: &mut NpcWalkTracker,
    ev_x: i32,
    ev_y: i32,
    gx: i32,
    gy: i32,
    step_spd: i32,
    is_solid: bool,
    just_computed_path: bool,
) -> Option<NpcWalkOutcome> {
    if tracker.path.is_empty() && !just_computed_path && tracker.repaths < 12 {
        tracker.repaths += 1;
        let (new_path, is_partial) =
            compute_path_state(grid, tracker, ev_x, ev_y, gx, gy, step_spd);
        if !new_path.is_empty() {
            tracker.path = new_path;
            tracker.path_idx = 0;
            tracker.is_partial = is_partial;
        }
    }

    while tracker.path_idx < tracker.path.len() {
        let (wx, wy) = tracker.path[tracker.path_idx];
        let wdx = (wx - ev_x) as f64;
        let wdy = (wy - ev_y) as f64;
        let w_dist = wdx.hypot(wdy);

        if is_world_blocked(grid, wx, wy) {
            if tracker.repaths < 12 {
                tracker.repaths += 1;
                let (new_path, is_partial) =
                    compute_path_state(grid, tracker, ev_x, ev_y, gx, gy, step_spd);
                if !new_path.is_empty() && !is_world_blocked(grid, new_path[0].0, new_path[0].1) {
                    tracker.path = new_path;
                    tracker.path_idx = 0;
                    tracker.is_partial = is_partial;
                    continue;
                }
            }
            break;
        }

        if w_dist <= (step_spd as f64) * 0.25 && tracker.path_idx + 1 < tracker.path.len() {
            tracker.path_idx += 1;
            continue;
        }

        if w_dist <= step_spd as f64 {
            let dir = direction_between(ev_x, ev_y, wx, wy);
            tracker.path_idx += 1;
            return Some(record_move(grid, tracker, wx, wy, dir, gx, gy, is_solid));
        }

        let cand_x = ev_x + ((wdx / w_dist) * (step_spd as f64)).round() as i32;
        let cand_y = ev_y + ((wdy / w_dist) * (step_spd as f64)).round() as i32;
        if (cand_x != ev_x || cand_y != ev_y) && !is_world_blocked(grid, cand_x, cand_y) {
            let dir = direction_between(ev_x, ev_y, wx, wy);
            return Some(record_move(
                grid, tracker, cand_x, cand_y, dir, gx, gy, is_solid,
            ));
        }

        if w_dist <= step_spd.max(28) as f64 {
            let dir = direction_between(ev_x, ev_y, wx, wy);
            tracker.path_idx += 1;
            return Some(record_move(grid, tracker, wx, wy, dir, gx, gy, is_solid));
        }

        if tracker.repaths < 12 {
            tracker.repaths += 1;
            let (new_path, is_partial) =
                compute_path_state(grid, tracker, ev_x, ev_y, gx, gy, step_spd);
            if !new_path.is_empty() && !is_world_blocked(grid, new_path[0].0, new_path[0].1) {
                tracker.path = new_path;
                tracker.path_idx = 0;
                tracker.is_partial = is_partial;
                continue;
            }
        }
        break;
    }
    None
}

/// Authentic SDLPAL `PAL_NPCWalkTo` (`script.c:31-98`) + `PAL_NPCWalkOneStep` (`scene.c:857-909`):
/// - Picks the 4-way isometric direction toward `(gx, gy)` (`0=S, 1=W, 2=N, 3=E`).
/// - Snaps directly to `(gx, gy)` when `|x_off| < speed * 2 || |y_off| < speed * 2`.
/// - Otherwise steps `(±2 * speed, ±speed)` with NO obstacle check and NO A* detour.
pub fn npc_walk_to_step(ev_x: i32, ev_y: i32, gx: i32, gy: i32, speed: i32) -> NpcWalkOutcome {
    let spd = speed.max(1);
    let x_off = gx - ev_x;
    let y_off = gy - ev_y;
    let dir = if y_off < 0 {
        if x_off < 0 {
            1
        } else {
            2
        }
    } else if x_off < 0 {
        0
    } else {
        3
    };
    let (nx, ny) = if x_off.abs() < spd * 2 || y_off.abs() < spd * 2 {
        (gx, gy)
    } else {
        let sx = if dir == 0 || dir == 1 { -2 * spd } else { 2 * spd };
        let sy = if dir == 1 || dir == 2 { -spd } else { spd };
        (ev_x + sx, ev_y + sy)
    };
    if nx == gx && ny == gy {
        NpcWalkOutcome::Done { x: nx, y: ny }
    } else {
        NpcWalkOutcome::Moved { x: nx, y: ny, dir }
    }
}

/// Advance one auto-tick of NPC movement toward `(gx, gy)` with sticky A* fallback.
pub fn npc_advance_walk(
    grid: &CollisionGrid,
    tracker: &mut NpcWalkTracker,
    ev_x: i32,
    ev_y: i32,
    gx: i32,
    gy: i32,
    step_spd: i32,
    is_solid: bool,
    leg_key: u64,
) -> NpcWalkOutcome {
    let step_spd = step_spd.max(1);
    let initial_dist = ((gx - ev_x) as f64).hypot((gy - ev_y) as f64);

    let mut just_computed_path = false;
    if tracker.leg_key != leg_key {
        tracker.reset();
        tracker.leg_key = leg_key;
        let init_budget = ((initial_dist / (step_spd as f64)).ceil() as u32) * 6 + 128;
        tracker.max_steps = init_budget.clamp(512, 4096);
        if is_solid && initial_dist > 0.0 && !is_line_of_sight_clear(grid, ev_x, ev_y, gx, gy) {
            let (path, is_partial) =
                compute_path_state(grid, tracker, ev_x, ev_y, gx, gy, step_spd);
            tracker.using_path = true;
            tracker.path = path;
            tracker.path_idx = 0;
            tracker.is_partial = is_partial;
            just_computed_path = true;
        }
    }

    let dx = (gx - ev_x) as f64;
    let dy = (gy - ev_y) as f64;
    let dist = dx.hypot(dy);
    if dist <= step_spd as f64 && (!is_solid || is_line_of_sight_clear(grid, ev_x, ev_y, gx, gy)) {
        return finish_walk(grid, tracker, ev_x, ev_y, gx, gy, is_solid, true);
    }
    if tracker.steps >= get_max_walk_steps(tracker) {
        return finish_walk(grid, tracker, ev_x, ev_y, gx, gy, is_solid, false);
    }

    if !is_solid || !tracker.using_path {
        let sx = ev_x + ((dx / dist) * (step_spd as f64)).round() as i32;
        let sy = ev_y + ((dy / dist) * (step_spd as f64)).round() as i32;
        if (sx != ev_x || sy != ev_y)
            && (!is_solid
                || (!is_world_blocked(grid, sx, sy)
                    && is_line_of_sight_clear(grid, ev_x, ev_y, sx, sy)))
        {
            let dir = direction_between(ev_x, ev_y, gx, gy);
            return record_move(grid, tracker, sx, sy, dir, gx, gy, is_solid);
        }
        if !is_solid {
            return finish_walk(grid, tracker, ev_x, ev_y, gx, gy, is_solid, true);
        }
        let (path, is_partial) =
            compute_path_state(grid, tracker, ev_x, ev_y, gx, gy, step_spd);
        tracker.using_path = true;
        tracker.path = path;
        tracker.path_idx = 0;
        tracker.is_partial = is_partial;
        just_computed_path = true;
    }

    if let Some(res) = follow_waypoints(
        grid,
        tracker,
        ev_x,
        ev_y,
        gx,
        gy,
        step_spd,
        is_solid,
        just_computed_path,
    ) {
        return res;
    }

    if (tracker.path.is_empty() || tracker.path_idx >= tracker.path.len())
        && dist <= 28.0
        && !is_world_blocked(grid, gx, gy)
        && is_line_of_sight_clear(grid, ev_x, ev_y, gx, gy)
    {
        let sx = if dist <= step_spd as f64 {
            gx
        } else {
            ev_x + ((dx / dist) * (step_spd as f64)).round() as i32
        };
        let sy = if dist <= step_spd as f64 {
            gy
        } else {
            ev_y + ((dy / dist) * (step_spd as f64)).round() as i32
        };
        if (sx != ev_x || sy != ev_y)
            && !is_world_blocked(grid, sx, sy)
            && is_line_of_sight_clear(grid, ev_x, ev_y, sx, sy)
        {
            let dir = direction_between(ev_x, ev_y, gx, gy);
            return record_move(grid, tracker, sx, sy, dir, gx, gy, is_solid);
        }
    }

    if !tracker.path.is_empty() && tracker.path_idx >= tracker.path.len() {
        if dist <= step_spd as f64
            && (!is_solid || is_line_of_sight_clear(grid, ev_x, ev_y, gx, gy))
        {
            return finish_walk(grid, tracker, ev_x, ev_y, gx, gy, is_solid, true);
        }
        if tracker.is_partial {
            if tracker.retries < 8 && tracker.stall < 6 {
                tracker.retries += 1;
                let (retry_path, is_partial) =
                    compute_path_state(grid, tracker, ev_x, ev_y, gx, gy, step_spd);
                if !retry_path.is_empty() {
                    let retry_last = *retry_path.last().unwrap();
                    let retry_end_dist =
                        ((retry_last.0 - gx) as f64).hypot((retry_last.1 - gy) as f64);
                    if !is_partial || retry_end_dist + 1.0 < dist {
                        tracker.path = retry_path;
                        tracker.path_idx = 0;
                        tracker.is_partial = is_partial;
                        if let Some(res) = follow_waypoints(
                            grid, tracker, ev_x, ev_y, gx, gy, step_spd, is_solid, false,
                        ) {
                            return res;
                        }
                    }
                }
            }
            if tracker.stall >= 6 {
                return finish_walk(grid, tracker, ev_x, ev_y, gx, gy, is_solid, false);
            }
        }
        if is_world_blocked(grid, gx, gy) && dist <= 28.0 && tracker.stall >= 6 {
            return finish_walk(grid, tracker, ev_x, ev_y, gx, gy, is_solid, false);
        }
    }

    let dir = direction_between(ev_x, ev_y, gx, gy);
    tracker.stall += 1;
    tracker.steps += 1;
    if tracker.stall >= 8 || tracker.steps >= get_max_walk_steps(tracker) {
        return finish_walk(grid, tracker, ev_x, ev_y, gx, gy, is_solid, false);
    }
    NpcWalkOutcome::Stalled { dir }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonsterStepOutcome {
    pub moved: bool,
    pub x: i32,
    pub y: i32,
    pub dir: u8,
    pub animate: bool,
}

#[inline]
fn xorshift32(s: &mut u32) -> u32 {
    let mut x = if *s == 0 { 0x9e3779b9 } else { *s };
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *s = x;
    x
}

/// Authentic SDLPAL `0x004C` (`PAL_MonsterChasePlayer`, `script.c:310-501`) + `PAL_NPCWalkOneStep`:
/// - When `chase_disabled` (Exorcism Fragrance): monster stays put and spins clockwise every 2
///   frames (`auto_frame_num & 1 != 0`).
/// - Outside `alert_dist` (`wChaseRange * 32 * mult`): `monster_speed = 0`, animates in place.
/// - Inside `alert_dist`: faces the leader, probes `(±16, ±8)` ahead, moves by `(±2*speed, ±speed)`
///   if clear (or `floating`), otherwise snaps back to nearest half-tile `(prevx, prevy)` with
///   SDLPAL's 4-direction `(±4, ±2)` anti-snag wall nudge. Always animates (`animate = true`).
#[allow(clippy::too_many_arguments)]
pub fn npc_monster_step(
    grid: &CollisionGrid,
    ev_x: i32,
    ev_y: i32,
    ev_dir: u8,
    has_leader: bool,
    lead_x: i32,
    lead_y: i32,
    alert_dist: i32,
    speed: i32,
    chase_disabled: bool,
    floating: bool,
    auto_frame_num: u32,
    rng_seed: u32,
) -> MonsterStepOutcome {
    npc_monster_step_with(
        |px, py| is_world_blocked(grid, px, py),
        |px, py| is_world_blocked(grid, px, py),
        ev_x,
        ev_y,
        ev_dir,
        has_leader,
        lead_x,
        lead_y,
        alert_dist,
        speed,
        chase_disabled,
        floating,
        auto_frame_num,
        rng_seed,
    )
}

/// Like [`npc_monster_step`], with separate probe (`fCheckEventObjects = TRUE`) and
/// nudge (`fCheckEventObjects = FALSE`) obstacle predicates matching SDLPAL `script.c:442,477`.
#[allow(clippy::too_many_arguments)]
pub fn npc_monster_step_with<FP, FN>(
    probe_blocked: FP,
    nudge_blocked: FN,
    ev_x: i32,
    ev_y: i32,
    ev_dir: u8,
    has_leader: bool,
    lead_x: i32,
    lead_y: i32,
    alert_dist: i32,
    speed: i32,
    chase_disabled: bool,
    floating: bool,
    auto_frame_num: u32,
    mut rng_seed: u32,
) -> MonsterStepOutcome
where
    FP: Fn(i32, i32) -> bool,
    FN: Fn(i32, i32) -> bool,
{
    let mut dir = ev_dir & 3;
    let mut cur_x = ev_x;
    let mut cur_y = ev_y;
    let mut monster_speed = 0i32;

    if chase_disabled {
        // SDLPAL `script.c:488-497`: Exorcism Fragrance makes monsters spin in place every 2 frames.
        if (auto_frame_num & 1) != 0 {
            dir = (dir + 1) & 3;
        }
    } else if has_leader {
        let mut dx = lead_x - ev_x;
        let mut dy = lead_y - ev_y;
        if dx == 0 {
            dx = if (xorshift32(&mut rng_seed) & 1) != 0 { -1 } else { 1 };
        }
        if dy == 0 {
            dy = if (xorshift32(&mut rng_seed) & 1) != 0 { -1 } else { 1 };
        }

        let (hx, hy, hh) = world_to_half_tile(ev_x, ev_y);
        let (prev_x, prev_y) = half_tile_to_world(hx, hy, hh);

        if dx.abs() + dy.abs() * 2 < alert_dist {
            dir = match (dx < 0, dy < 0) {
                (true, true) => 1,   // kDirWest (NW)
                (true, false) => 0,  // kDirSouth (SW)
                (false, true) => 2,  // kDirNorth (NE)
                (false, false) => 3, // kDirEast (SE)
            };

            let probe_x = ev_x + dx.signum() * 16;
            let probe_y = ev_y + dy.signum() * 8;

            if floating {
                monster_speed = speed.max(1);
            } else {
                if !probe_blocked(probe_x, probe_y) {
                    monster_speed = speed.max(1);
                } else {
                    cur_x = prev_x;
                    cur_y = prev_y;
                }

                // SDLPAL `script.c:452-482`: 4-direction (±4, ±2) anti-corner-snag nudge.
                for (ox, oy) in [(-4, 2), (-4, -2), (4, -2), (4, 2)] {
                    cur_x += ox;
                    cur_y += oy;
                    if nudge_blocked(cur_x, cur_y) {
                        cur_x = prev_x;
                        cur_y = prev_y;
                    }
                }
            }
        }
    }

    // SDLPAL `PAL_NPCWalkOneStep(id, wMonsterSpeed)` (`scene.c:893-894`):
    if monster_speed > 0 {
        let (sx, sy) = match dir & 3 {
            0 => (-2 * monster_speed, monster_speed),
            1 => (-2 * monster_speed, -monster_speed),
            2 => (2 * monster_speed, -monster_speed),
            _ => (2 * monster_speed, monster_speed),
        };
        cur_x = (cur_x + sx).clamp(16, 2032);
        cur_y = (cur_y + sy).clamp(16, 2032);
    }

    MonsterStepOutcome {
        moved: cur_x != ev_x || cur_y != ev_y,
        x: cur_x,
        y: cur_y,
        dir,
        animate: true,
    }
}

/// SDLPAL `0x000B..0x000E` (`PAL_NPCWalkOneStep(id, 2)`): `dx = ±4, dy = ±2`.
pub fn npc_walk_dir(
    grid: &CollisionGrid,
    ev_x: i32,
    ev_y: i32,
    dir: u8,
    is_solid: bool,
) -> (i32, i32) {
    let (dx, dy) = match dir & 3 {
        0 => (-4, 2),
        1 => (-4, -2),
        2 => (4, -2),
        _ => (4, 2),
    };
    let nx = ev_x + dx;
    let ny = ev_y + dy;
    if !is_solid || !is_world_blocked(grid, nx, ny) {
        (nx, ny)
    } else {
        (ev_x, ev_y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdlpal_monster_chase_speed_idle_incense_and_wall_snap() {
        let mut grid = CollisionGrid::empty();
        // 1. Outside alert_dist: stays put and keeps animating.
        let idle = npc_monster_step(&grid, 320, 320, 0, true, 900, 900, 256, 4, false, false, 1, 7);
        assert_eq!((idle.x, idle.y, idle.dir, idle.moved, idle.animate), (320, 320, 0, false, true));

        // 2. Inside alert_dist: honors speed=2 (±4,±2), speed=4 (±8,±4), speed=8 (±16,±8).
        for (spd, dx, dy) in [(2, 4, 2), (4, 8, 4), (8, 16, 8)] {
            let s = npc_monster_step(&grid, 320, 320, 0, true, 400, 360, 256, spd, false, false, 1, 7);
            assert_eq!((s.x, s.y, s.dir, s.moved, s.animate), (320 + dx, 320 + dy, 3, true, true));
        }

        // 3. Exorcism Fragrance: stays in place, spins clockwise only on odd auto_frame_num.
        let inc_even = npc_monster_step(&grid, 320, 320, 1, true, 352, 336, 256, 4, true, false, 2, 7);
        assert_eq!((inc_even.x, inc_even.y, inc_even.dir, inc_even.moved, inc_even.animate), (320, 320, 1, false, true));
        let inc_odd = npc_monster_step(&grid, 320, 320, 1, true, 352, 336, 256, 4, true, false, 3, 7);
        assert_eq!((inc_odd.x, inc_odd.y, inc_odd.dir, inc_odd.moved, inc_odd.animate), (320, 320, 2, false, true));

        // 4. Blocked probe tile ahead: does NOT side-slide around walls, stays on half-tile center.
        let (bx, by, bh) = world_to_half_tile(336, 328);
        grid.set_blocked(bx, by, bh, true);
        let blk = npc_monster_step(&grid, 320, 320, 0, true, 400, 360, 256, 4, false, false, 1, 7);
        assert_eq!((blk.x, blk.y, blk.dir, blk.moved, blk.animate), (320, 320, 3, false, true));

        // 5. npc_walk_dir moves exact SDLPAL (±4, ±2) per step.
        let open = CollisionGrid::empty();
        assert_eq!(npc_walk_dir(&open, 320, 320, 0, true), (316, 322));
        assert_eq!(npc_walk_dir(&open, 320, 320, 1, true), (316, 318));
        assert_eq!(npc_walk_dir(&open, 320, 320, 2, true), (324, 318));
        assert_eq!(npc_walk_dir(&open, 320, 320, 3, true), (324, 322));
    }

    #[test]
    fn sdlpal_npc_walk_to_step_straight_line_and_issue84() {
        // All 4 directions at iSpeed = 2, 3, 4, 8 match SDLPAL (±2*speed, ±speed).
        for spd in [2, 3, 4, 8] {
            assert_eq!(
                npc_walk_to_step(500, 500, 300, 700, spd),
                NpcWalkOutcome::Moved { x: 500 - 2 * spd, y: 500 + spd, dir: 0 }
            );
            assert_eq!(
                npc_walk_to_step(500, 500, 300, 300, spd),
                NpcWalkOutcome::Moved { x: 500 - 2 * spd, y: 500 - spd, dir: 1 }
            );
            assert_eq!(
                npc_walk_to_step(500, 500, 700, 300, spd),
                NpcWalkOutcome::Moved { x: 500 + 2 * spd, y: 500 - spd, dir: 2 }
            );
            assert_eq!(
                npc_walk_to_step(500, 500, 700, 700, spd),
                NpcWalkOutcome::Moved { x: 500 + 2 * spd, y: 500 + spd, dir: 3 }
            );
        }

        // Snap directly to goal when |x_off| < speed * 2 || |y_off| < speed * 2 (script.c:81).
        assert_eq!(
            npc_walk_to_step(500, 500, 505, 700, 3),
            NpcWalkOutcome::Done { x: 505, y: 700 }
        );
        assert_eq!(
            npc_walk_to_step(500, 500, 700, 502, 3),
            NpcWalkOutcome::Done { x: 700, y: 502 }
        );
        assert_eq!(
            npc_walk_to_step(500, 500, 500, 500, 3),
            NpcWalkOutcome::Done { x: 500, y: 500 }
        );

        // Regression (#84): Scene #19 ev#271 s_2223 walks straight NE (864,800) -> (948,758)
        // in 14 ticks toward (37*32, 7*16) = (1184, 112) instead of detouring SW across the bridge.
        let (mut x, mut y) = (864, 800);
        for _ in 0..14 {
            match npc_walk_to_step(x, y, 1184, 112, 3) {
                NpcWalkOutcome::Moved { x: nx, y: ny, dir } => {
                    assert_eq!(dir, 2, "ev#271 must face North-East toward Shuiyue Palace");
                    x = nx;
                    y = ny;
                }
                other => panic!("expected Moved during first 14 ticks, got {other:?}"),
            }
        }
        assert_eq!((x, y), (948, 758));
    }
}
