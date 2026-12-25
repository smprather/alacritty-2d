//! Pointer and focus input from core protocol events, for servers without XInput 2.
//!
//! Keys come as core events either way. Drags keep being reported outside the window
//! because a core button press grabs the pointer for the window until the release.
//! There is one virtual pointer, and no touch, smooth scrolling or device events.

use x11_dl::xlib::{self, XButtonEvent, XCrossingEvent, XFocusChangeEvent, XMotionEvent};
use x11rb::protocol::xproto;

use super::{button_event, EventProcessor};
use crate::dpi::PhysicalPosition;
use crate::event::{ElementState, Event, WindowEvent};
use crate::event_loop::ActiveEventLoop as RootAEL;
use crate::platform_impl::x11::{mkdid, mkwid, util};

fn pointer() -> crate::event::DeviceId {
    mkdid(util::VIRTUAL_CORE_POINTER)
}

impl EventProcessor {
    pub(super) fn core_button_input<T: 'static, F>(&mut self, xev: &XButtonEvent, mut callback: F)
    where
        F: FnMut(&RootAEL, Event<T>),
    {
        self.core_pointer_state(xev.time, xev.state, &mut callback);

        let state = if xev.type_ == xlib::ButtonPress {
            ElementState::Pressed
        } else {
            ElementState::Released
        };

        // A wheel step is a press and release of buttons 4 to 7; count it once.
        if (4..=7).contains(&xev.button) && state == ElementState::Released {
            return;
        }

        let window_id = mkwid(xev.window as xproto::Window);
        let event = button_event(pointer(), xev.button, state);
        callback(&self.target, Event::WindowEvent { window_id, event });
    }

    pub(super) fn core_mouse_motion<T: 'static, F>(&mut self, xev: &XMotionEvent, mut callback: F)
    where
        F: FnMut(&RootAEL, Event<T>),
    {
        self.core_pointer_state(xev.time, xev.state, &mut callback);

        self.core_cursor_moved(xev.window as xproto::Window, (xev.x, xev.y), &mut callback);
    }

    /// Report the pointer's position unless it's the one reported last.
    fn core_cursor_moved<T: 'static, F>(
        &mut self,
        window: xproto::Window,
        (x, y): (i32, i32),
        mut callback: F,
    ) where
        F: FnMut(&RootAEL, Event<T>),
    {
        let new_cursor_pos = (f64::from(x), f64::from(y));
        let cursor_moved = self.with_window(window, |window| {
            util::maybe_change(&mut window.shared_state_lock().cursor_pos, new_cursor_pos)
        });

        if cursor_moved == Some(true) {
            let position = PhysicalPosition::new(new_cursor_pos.0, new_cursor_pos.1);
            let event = WindowEvent::CursorMoved { device_id: pointer(), position };
            callback(&self.target, Event::WindowEvent { window_id: mkwid(window), event });
        }
    }

    pub(super) fn core_mouse_enter<T: 'static, F>(&mut self, xev: &XCrossingEvent, mut callback: F)
    where
        F: FnMut(&RootAEL, Event<T>),
    {
        Self::window_target(&self.target).xconn.set_timestamp(xev.time as xproto::Timestamp);

        let window = xev.window as xproto::Window;
        if !self.window_exists(window) {
            return;
        }

        let window_id = mkwid(window);
        let device_id = pointer();
        let event = WindowEvent::CursorEntered { device_id };
        callback(&self.target, Event::WindowEvent { window_id, event });

        let position = PhysicalPosition::new(f64::from(xev.x), f64::from(xev.y));
        let event = WindowEvent::CursorMoved { device_id, position };
        callback(&self.target, Event::WindowEvent { window_id, event });
    }

    pub(super) fn core_mouse_left<T: 'static, F>(&mut self, xev: &XCrossingEvent, mut callback: F)
    where
        F: FnMut(&RootAEL, Event<T>),
    {
        self.core_pointer_state(xev.time, xev.state, &mut callback);

        let window = xev.window as xproto::Window;
        if self.window_exists(window) {
            let event = WindowEvent::CursorLeft { device_id: pointer() };
            callback(&self.target, Event::WindowEvent { window_id: mkwid(window), event });
        }

        // nxagent leaves out the motion event for the step which takes a drag out of the
        // window. The crossing event has the position.
        const BUTTONS: u32 = xlib::Button1Mask | xlib::Button2Mask | xlib::Button3Mask;
        if xev.state & BUTTONS != 0 {
            self.core_cursor_moved(window, (xev.x, xev.y), &mut callback);
        }
    }

    pub(super) fn core_focused<T: 'static, F>(&mut self, xev: &XFocusChangeEvent, mut callback: F)
    where
        F: FnMut(&RootAEL, Event<T>),
    {
        let window = xev.window as xproto::Window;

        // Unlike XInput 2's, the event doesn't say where the pointer is.
        let position = Self::window_target(&self.target)
            .xconn
            .query_pointer(window, util::VIRTUAL_CORE_POINTER)
            .map(|reply| {
                let float = crate::platform_impl::x11::xinput_fp1616_to_float;
                PhysicalPosition::new(float(reply.win_x), float(reply.win_y))
            })
            .unwrap_or_default();

        self.focused(window, util::VIRTUAL_CORE_POINTER, position, &mut callback);
    }

    pub(super) fn core_unfocused<T: 'static, F>(&mut self, xev: &XFocusChangeEvent, mut callback: F)
    where
        F: FnMut(&RootAEL, Event<T>),
    {
        self.unfocused(xev.window as xproto::Window, &mut callback);
    }

    /// Take the timestamp and modifiers a core pointer event carries.
    fn core_pointer_state<T: 'static, F>(
        &mut self,
        time: xlib::Time,
        state: std::os::raw::c_uint,
        mut callback: F,
    ) where
        F: FnMut(&RootAEL, Event<T>),
    {
        Self::window_target(&self.target).xconn.set_timestamp(time as xproto::Timestamp);

        // As with XInput 2, an unfocused window has no modifiers.
        if let Some(window) = self.active_window {
            self.update_mods_from_core_event(mkwid(window), state as u16, &mut callback);
        }
    }
}
