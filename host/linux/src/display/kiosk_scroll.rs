//! Opt-in, single-finger vertical scrolling for the KMS kiosk probe.
//! The presenter owns logical scrolling/virtualization; this shell owns touch physics.
use crate::input::InputEvent;
use exact_painted::{
    presenter::{PanSet, PointerKind},
    Presenter,
};
use exact_runner::DataSource;

// Rendering may queue several evdev reports. Sample the final position once per
// batch, rather than treating dispatch microseconds as the finger's travel time.
pub(super) fn coalesce(events: Vec<InputEvent>) -> Vec<InputEvent> {
    let mut out = Vec::with_capacity(events.len());
    for event in events {
        if let InputEvent::Absolute(x, y, Some(source @ (_, Some(PointerKind::Touch)))) = event {
            if let Some(InputEvent::Absolute(last_x, last_y, Some(last_source))) = out.last_mut() {
                if *last_source == source {
                    *last_x = x.or(*last_x);
                    *last_y = y.or(*last_y);
                    continue;
                }
            }
        }
        out.push(event);
    }
    out
}

#[derive(Clone, Copy)]
enum Phase {
    Pending { origin: (f32, f32), claims: PanSet },
    Dragging,
    Coasting,
}
struct Gesture {
    id: u32,
    device: u32,
    host: u64,
    phase: Phase,
    position: f32,
    velocity: f32,
    last: (f32, f32),
    moved_at: f64,
    tick_at: f64,
    height: f32,
}
#[derive(Default)]
pub(super) struct TouchScroll {
    gesture: Option<Gesture>,
}
fn drag(mut position: f32, mut delta: f32, max: f32, height: f32) -> f32 {
    if (0. ..=max).contains(&position) {
        let next = position + delta;
        position = next.clamp(0., max);
        delta = next - position;
    }
    let edge = position.clamp(0., max);
    let over = position - edge;
    let resistance = 0.55 * (1. - (over.abs() / height.max(1.)).min(1.)).powi(2);
    let next = over + delta * resistance;
    if over != 0. && next.signum() != over.signum() {
        (edge + delta + over / resistance).clamp(0., max)
    } else {
        edge + next
    }
}
fn coast(position: &mut f32, velocity: &mut f32, max: f32, dt: f32) {
    let bound = position.clamp(0., max);
    if *position != bound {
        // Closed-form critically damped spring; stable even when frames are late.
        let x = *position - bound;
        let w = 10.;
        let c = *velocity + w * x;
        let decay = (-w * dt).exp();
        *position = bound + (x + c * dt) * decay;
        *velocity = (*velocity - w * c * dt) * decay;
    } else {
        let decay = (-dt / 0.5).exp();
        *position += *velocity * 0.5 * (1. - decay);
        *velocity *= decay;
    }
}
impl TouchScroll {
    pub(super) fn animating(&self) -> bool {
        self.gesture
            .as_ref()
            .is_some_and(|g| matches!(g.phase, Phase::Coasting))
    }
    pub(super) fn clear<D: DataSource>(&mut self, p: &mut Presenter<D>) {
        self.gesture = None;
        p.kiosk_clear_overscroll();
    }
    pub(super) fn input<D: DataSource>(
        &mut self,
        p: &mut Presenter<D>,
        pointer: (f32, f32),
        event: InputEvent,
        now: f64,
    ) -> bool {
        match event {
            InputEvent::TouchDown(device, None | Some(PointerKind::Touch)) => {
                let under = p.scrollers_at(pointer.0, pointer.1);
                let claims = under.claims;
                let target = (!claims.contains(PanSet::Y) && under.field.is_none())
                    .then(|| under.chain.into_iter().find(|s| s.id != 0 && s.axes.1))
                    .flatten();
                let Some(s) = target else {
                    self.clear(p);
                    return false;
                };
                let catch = !claims.intersects(PanSet::Y)
                    && self.gesture.as_ref().is_some_and(|g| {
                        g.id == s.id && g.host == p.hosts() && matches!(g.phase, Phase::Coasting)
                    });
                let position = s.offset.1
                    + p.kiosk_overscroll()
                        .filter(|(id, _)| *id == s.id)
                        .map_or(0., |(_, y)| y);
                self.gesture = Some(Gesture {
                    id: s.id,
                    device,
                    host: p.hosts(),
                    phase: if catch {
                        Phase::Dragging
                    } else {
                        Phase::Pending {
                            origin: pointer,
                            claims,
                        }
                    },
                    position,
                    velocity: 0.,
                    last: pointer,
                    moved_at: now,
                    tick_at: now,
                    height: s.port[3],
                });
                if catch {
                    let _ = p.pointer_cancel(now);
                }
                catch
            }
            InputEvent::Absolute(_, _, Some((device, _))) => {
                let Some(g) = &mut self.gesture else {
                    return false;
                };
                if g.device != device || matches!(g.phase, Phase::Coasting) {
                    return false;
                }
                let next = pointer;
                let Some(s) = p.kiosk_scroll_state(g.id).filter(|_| g.host == p.hosts()) else {
                    self.clear(p);
                    return false;
                };
                if let Phase::Pending { origin, claims } = g.phase {
                    let dx = next.0 - origin.0;
                    let dy = next.1 - origin.1;
                    if dy.abs() < 8. || dy.abs() <= dx.abs() {
                        g.last = next;
                        return false;
                    }
                    if claims.intersects(PanSet::from_delta(false, dx.into(), dy.into())) {
                        self.clear(p);
                        return false;
                    }
                    let _ = p.pointer_cancel(now);
                    g.phase = Phase::Dragging;
                }
                // evdev repeats the contact position before its release even when it stayed still.
                // Coasting starts with the velocity of the last movement.
                if next == g.last {
                    return true;
                }
                let before = g.position;
                g.position = drag(g.position, g.last.1 - next.1, s.max.1, g.height);
                let after = g.position;
                let dt = ((now - g.moved_at) / 1000.) as f32;
                if dt > 0. {
                    let sample = ((after - before) / dt).clamp(-8000., 8000.);
                    g.velocity = if dt > 0.08 {
                        sample
                    } else {
                        // Keep the smoothing time constant when rendering batches reports.
                        let decay = (-dt / 0.05).exp();
                        g.velocity * decay + sample * (1. - decay)
                    };
                }
                g.last = next;
                g.moved_at = now;
                p.kiosk_scroll_to(
                    g.id,
                    g.position.clamp(0., s.max.1),
                    after - g.position.clamp(0., s.max.1),
                );
                true
            }
            InputEvent::TouchUp(device) => {
                let Some(g) = &mut self.gesture else {
                    return false;
                };
                if g.device != device || matches!(g.phase, Phase::Coasting) {
                    return false;
                }
                if matches!(g.phase, Phase::Pending { .. }) {
                    self.clear(p);
                    return false;
                }
                let Some(_) = p.kiosk_scroll_state(g.id) else {
                    self.clear(p);
                    return true;
                };
                if now - g.moved_at > 80. {
                    g.velocity = 0.;
                }
                g.phase = Phase::Coasting;
                g.tick_at = now;
                true
            }
            _ => false,
        }
    }
    pub(super) fn tick<D: DataSource>(&mut self, p: &mut Presenter<D>, now: f64) {
        let Some(g) = &mut self.gesture else {
            return;
        };
        if !matches!(g.phase, Phase::Coasting) {
            return;
        }
        let Some(s) = p.kiosk_scroll_state(g.id).filter(|_| g.host == p.hosts()) else {
            self.clear(p);
            return;
        };
        let dt = (((now - g.tick_at) / 1000.) as f32).max(0.);
        g.tick_at = now;
        coast(&mut g.position, &mut g.velocity, s.max.1, dt);
        let bound = g.position.clamp(0., s.max.1);
        let decay_time = if g.position == bound { 0.5 } else { 0.1 };
        let settled = g.velocity.abs() * decay_time < 0.5 && (g.position - bound).abs() < 0.5;
        p.kiosk_scroll_to(g.id, bound, if settled { 0. } else { g.position - bound });
        if settled {
            self.clear(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use exact_painted::presenter::PainterChoice;
    use std::path::PathBuf;

    fn fixture() -> (Presenter<()>, TouchScroll, (f32, f32), u32) {
        fixture_with_touch_action("auto")
    }
    fn fixture_with_touch_action(action: &str) -> (Presenter<()>, TouchScroll, (f32, f32), u32) {
        let plan = contract::compile(&format!(
            r#"component App
  view
    column width=400 height=500
      box height=100 flex-shrink=0
      column testId="list" width=400 height=400 flex-shrink=0 overflow-y="scroll"
        box width=400 height=2000 flex-shrink=0 background-color="red" touch-action="{action}"
"#
        ))
        .unwrap();
        let mut p = Presenter::boot_with(
            &plan.encode(),
            (),
            (400., 500.),
            1.,
            PathBuf::from("."),
            PainterChoice::Cpu,
        )
        .unwrap()
        .0;
        let id = p
            .scrollers_at(200., 300.)
            .chain
            .into_iter()
            .find(|s| s.id != 0 && s.axes.1)
            .unwrap()
            .id;
        (p, TouchScroll::default(), (200., 300.), id)
    }
    fn touch(x: Option<f32>, y: Option<f32>) -> InputEvent {
        InputEvent::Absolute(x, y, Some((1, Some(PointerKind::Touch))))
    }
    fn input(
        s: &mut TouchScroll,
        p: &mut Presenter<()>,
        point: &mut (f32, f32),
        event: InputEvent,
        now: f64,
    ) -> bool {
        if let InputEvent::Absolute(x, y, _) = event {
            point.0 = x.map_or(point.0, |v| v * 400.);
            point.1 = y.map_or(point.1, |v| v * 500.);
        }
        s.input(p, *point, event, now)
    }
    #[test]
    fn dragged_and_caught_touches_hold_reloads_until_the_finger_lifts_or_is_lost() {
        use exact_painted::presenter::ReloadResult;
        let next = contract::compile("component App\n  view\n    text \"next\"\n")
            .unwrap()
            .encode();
        for (catch, end) in [
            (false, InputEvent::TouchUp(1)),
            (true, InputEvent::TouchUp(1)),
            (true, InputEvent::Cancel),
        ] {
            let (mut p, scroll, at, _) = fixture();
            let mut pointer = super::super::pointer::Pointer::new(at);
            pointer.scroll = Some(scroll);
            let mut send = |p: &mut Presenter<()>, event, now| {
                super::super::pointer::dispatch(p, &mut pointer, ((400., 500.), 1.), event, now)
                    .unwrap();
            };
            send(
                &mut p,
                InputEvent::TouchDown(1, Some(PointerKind::Touch)),
                0.,
            );
            send(&mut p, touch(None, Some(0.4)), 20.);
            if catch {
                send(&mut p, InputEvent::TouchUp(1), 21.);
                send(
                    &mut p,
                    InputEvent::TouchDown(1, Some(PointerKind::Touch)),
                    22.,
                );
            }
            let before = p.hosts();
            assert_eq!(p.reload(&next, ()).unwrap(), ReloadResult::Held("pointer"));
            send(&mut p, end, 30.);
            p.run_commands(|| ());
            assert_eq!(p.hosts(), before + 1);
        }
    }
    #[test]
    fn kiosk_scroll_keeps_secondary_contacts_out_of_the_drag() {
        use super::super::pointer::{dispatch, Pointer};
        use exact_painted::presenter::ReloadResult;
        let (mut p, scroll, at, id) = fixture();
        let mut pointer = Pointer::new(at);
        pointer.scroll = Some(scroll);
        let send = |p: &mut Presenter<()>, pointer: &mut Pointer, event, now| {
            dispatch(p, pointer, ((400., 500.), 1.), event, now).unwrap();
        };
        let second =
            |y| InputEvent::Absolute(Some(0.5), Some(y), Some((2, Some(PointerKind::Touch))));
        for (now, event) in [
            (0., InputEvent::TouchDown(1, Some(PointerKind::Touch))),
            (1., second(0.6)),
            (2., InputEvent::TouchDown(2, Some(PointerKind::Touch))),
            (20., second(0.2)),
            (21., InputEvent::TouchUp(2)),
        ] {
            send(&mut p, &mut pointer, event, now);
        }
        assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 0.);
        send(&mut p, &mut pointer, touch(None, Some(0.4)), 40.);
        assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 100.);
        send(
            &mut p,
            &mut pointer,
            InputEvent::TouchDown(2, Some(PointerKind::Touch)),
            41.,
        );
        send(&mut p, &mut pointer, InputEvent::TouchUp(1), 42.);
        assert!(pointer.scroll.as_ref().unwrap().animating());
        let next = contract::compile("component App\n  view\n    text \"next\"\n")
            .unwrap()
            .encode();
        let before = p.hosts();
        assert_eq!(p.reload(&next, ()).unwrap(), ReloadResult::Held("pointer"));
        send(&mut p, &mut pointer, InputEvent::TouchUp(2), 43.);
        p.run_commands(|| ());
        assert_eq!(p.hosts(), before + 1);
    }

    #[test]
    fn kiosk_scroll_clears_on_pen_takeover_or_an_uncertified_release() {
        use super::super::pointer::{dispatch, Pointer};
        for pen in [false, true] {
            let (mut p, scroll, at, id) = fixture();
            let shown = p.display_frame().unwrap();
            assert!(p.display_complete(&shown));
            let mut pointer = Pointer::new(at);
            pointer.scroll = Some(scroll);
            let map = ((400., 500.), 1.);
            dispatch(
                &mut p,
                &mut pointer,
                map,
                InputEvent::TouchDown(1, Some(PointerKind::Touch)),
                0.,
            )
            .unwrap();
            dispatch(&mut p, &mut pointer, map, touch(None, Some(0.8)), 20.).unwrap();
            assert!(p.kiosk_overscroll().is_some());
            if pen {
                dispatch(
                    &mut p,
                    &mut pointer,
                    map,
                    InputEvent::TouchDown(2, Some(PointerKind::Pen)),
                    21.,
                )
                .unwrap();
                dispatch(&mut p, &mut pointer, map, touch(None, Some(0.4)), 22.).unwrap();
            } else {
                assert!(dispatch(
                    &mut p,
                    &mut pointer,
                    ((800., 1000.), 1.),
                    InputEvent::TouchUp(1),
                    21.,
                )
                .is_err());
                assert!(p.replacement_pending().is_none());
            }
            assert!(pointer.scroll.as_ref().unwrap().gesture.is_none());
            assert!(p.kiosk_overscroll().is_none());
            assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 0.);
        }
    }
    #[test]
    fn kiosk_scroll_tap_drag_fling_and_catch() {
        let (mut p, mut s, mut point, id) = fixture();
        assert!(!input(
            &mut s,
            &mut p,
            &mut point,
            InputEvent::TouchDown(1, Some(PointerKind::Touch)),
            0.
        ));
        assert!(!input(
            &mut s,
            &mut p,
            &mut point,
            InputEvent::TouchUp(1),
            10.
        ));
        assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 0.);
        input(
            &mut s,
            &mut p,
            &mut point,
            InputEvent::TouchDown(1, Some(PointerKind::Touch)),
            20.,
        );
        assert!(input(
            &mut s,
            &mut p,
            &mut point,
            touch(None, Some(0.4)),
            40.
        ));
        assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 100.);
        assert!(input(
            &mut s,
            &mut p,
            &mut point,
            InputEvent::TouchUp(1),
            41.
        ));
        s.tick(&mut p, 57.);
        let moving = p.kiosk_scroll_state(id).unwrap().offset.1;
        assert!(moving > 100.);
        assert!(input(
            &mut s,
            &mut p,
            &mut point,
            InputEvent::TouchDown(1, Some(PointerKind::Touch)),
            58.
        ));
        assert!(!s.animating());
        s.tick(&mut p, 100.);
        assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, moving);
    }
    #[test]
    fn kiosk_scroll_direction_is_chosen_once_past_slop() {
        for (action, dy, allowed) in [
            ("pan-x pan-up", 80., true),
            ("pan-x pan-up", -80., false),
            ("pan-x pan-down", 80., false),
            ("pan-x pan-down", -80., true),
        ] {
            let (mut p, mut scroll, mut point, id) = fixture_with_touch_action(action);
            p.kiosk_scroll_to(id, 400., 0.);
            input(
                &mut scroll,
                &mut p,
                &mut point,
                InputEvent::TouchDown(1, Some(PointerKind::Touch)),
                0.,
            );
            assert!(!input(
                &mut scroll,
                &mut p,
                &mut point,
                touch(None, Some((300. - dy / 20.) / 500.)),
                10.,
            ));
            assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 400.);
            for (now, delta) in [(20., dy), (40., -dy)] {
                assert_eq!(
                    input(
                        &mut scroll,
                        &mut p,
                        &mut point,
                        touch(None, Some((300. + delta) / 500.)),
                        now,
                    ),
                    allowed,
                    "{action}: first {dy}, now {delta}",
                );
                assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1 != 400., allowed);
            }
        }
    }
    #[test]
    fn kiosk_scroll_overscroll_keeps_logical_offset_and_returns() {
        let (mut p, mut s, mut point, id) = fixture();
        input(
            &mut s,
            &mut p,
            &mut point,
            InputEvent::TouchDown(1, Some(PointerKind::Touch)),
            0.,
        );
        input(&mut s, &mut p, &mut point, touch(None, Some(0.8)), 20.);
        assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 0.);
        let over = p.kiosk_overscroll().unwrap().1;
        assert!(over < 0. && over > -100.);
        input(&mut s, &mut p, &mut point, InputEvent::TouchUp(1), 150.);
        // Catch and release a bounce without changing its visual position.
        input(
            &mut s,
            &mut p,
            &mut point,
            InputEvent::TouchDown(1, Some(PointerKind::Touch)),
            151.,
        );
        input(&mut s, &mut p, &mut point, InputEvent::TouchUp(1), 152.);
        assert!((s.gesture.as_ref().unwrap().position - over).abs() < 0.001);
        for n in 1..180 {
            s.tick(&mut p, 152. + n as f64 * 16.);
        }
        assert!(!s.animating());
        assert!(p.kiosk_overscroll().is_none());
        assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 0.);
    }
    #[test]
    fn kiosk_scroll_queued_motion_keeps_press_and_release_boundaries() {
        let events = coalesce(vec![
            touch(Some(0.5), Some(0.8)),
            InputEvent::TouchDown(1, Some(PointerKind::Touch)),
            touch(None, Some(0.7)),
            touch(Some(0.6), None),
            touch(None, Some(0.5)),
            InputEvent::TouchUp(1),
        ]);
        assert_eq!(
            events,
            vec![
                touch(Some(0.5), Some(0.8)),
                InputEvent::TouchDown(1, Some(PointerKind::Touch)),
                touch(Some(0.6), Some(0.5)),
                InputEvent::TouchUp(1)
            ]
        );
        let distinct = vec![
            touch(Some(0.5), None),
            InputEvent::Absolute(None, Some(0.4), Some((2, Some(PointerKind::Touch)))),
            touch(None, Some(0.3)),
            InputEvent::Absolute(None, Some(0.2), Some((1, Some(PointerKind::Pen)))),
            touch(None, Some(0.1)),
        ];
        assert_eq!(coalesce(distinct.clone()), distinct);
    }
    #[test]
    fn kiosk_scroll_same_batch_does_not_invent_velocity() {
        let (mut p, mut s, mut point, id) = fixture();
        input(
            &mut s,
            &mut p,
            &mut point,
            InputEvent::TouchDown(1, Some(PointerKind::Touch)),
            100.,
        );
        input(&mut s, &mut p, &mut point, touch(None, Some(0.4)), 100.);
        input(&mut s, &mut p, &mut point, InputEvent::TouchUp(1), 100.);
        s.tick(&mut p, 116.);
        assert_eq!(p.kiosk_scroll_state(id).unwrap().offset.1, 100.);
        assert!(!s.animating());
    }
    #[test]
    fn kiosk_scroll_velocity_is_independent_of_report_frequency() {
        let mut velocities = Vec::new();
        for step in [10, 50] {
            let (mut p, mut s, mut point, _) = fixture();
            input(
                &mut s,
                &mut p,
                &mut point,
                InputEvent::TouchDown(1, Some(PointerKind::Touch)),
                0.,
            );
            for t in (step..=200).step_by(step) {
                input(
                    &mut s,
                    &mut p,
                    &mut point,
                    touch(None, Some((300. - t as f32) / 500.)),
                    t as f64,
                );
            }
            let velocity = s.gesture.as_ref().unwrap().velocity;
            input(
                &mut s,
                &mut p,
                &mut point,
                touch(Some(0.5), Some(0.2)),
                220.,
            );
            input(&mut s, &mut p, &mut point, InputEvent::TouchUp(1), 220.);
            assert_eq!(s.gesture.as_ref().unwrap().velocity, velocity);
            velocities.push(velocity);
        }
        assert!((velocities[0] - velocities[1]).abs() < 1.);
    }
    #[test]
    fn kiosk_scroll_append_keeps_the_displayed_position() {
        let position = drag(1600., 200., 1600., 400.);
        assert!(position > 1600.);
        assert_eq!(drag(position, 0., 3200., 400.), position);
    }
    #[test]
    fn kiosk_scroll_spring_settles_under_irregular_frames() {
        for start in [-100., 1700.] {
            let (mut position, mut velocity) = (start, 2000.);
            for n in 0..240 {
                coast(
                    &mut position,
                    &mut velocity,
                    1600.,
                    if n % 2 == 0 { 0.05 } else { 0.008 },
                );
            }
            assert!(position.is_finite());
            assert!(velocity.abs() < 1.);
            assert!((position - position.clamp(0., 1600.)).abs() < 0.5);
        }
    }
}
