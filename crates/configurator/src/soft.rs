//! Minimal softbuffer floor probe: one CPU framebuffer, borderless winit window.

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::num::NonZeroU32;
    use std::rc::Rc;

    use softbuffer::{Context, Surface};
    use winit::application::ApplicationHandler;
    use winit::dpi::LogicalSize;
    use winit::event::WindowEvent;
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::window::{Window, WindowId};

    struct App {
        context: Option<Context<winit::event_loop::OwnedDisplayHandle>>,
        window: Option<Rc<Window>>,
        surface: Option<Surface<winit::event_loop::OwnedDisplayHandle, Rc<Window>>>,
    }

    impl ApplicationHandler for App {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.window.is_some() {
                return;
            }
            let attrs = Window::default_attributes()
                .with_title("Soft")
                .with_decorations(false)
                .with_inner_size(LogicalSize::new(1200.0, 760.0))
                .with_resizable(false);
            let window = Rc::new(event_loop.create_window(attrs).unwrap());
            window.set_outer_position(winit::dpi::PhysicalPosition::new(2000, 178));
            let context = Context::new(event_loop.owned_display_handle()).unwrap();
            let surface = Surface::new(&context, window.clone()).unwrap();
            self.context = Some(context);
            self.surface = Some(surface);
            self.window = Some(window);
            self.window.as_ref().unwrap().request_redraw();
        }

        fn window_event(
            &mut self,
            event_loop: &ActiveEventLoop,
            _id: WindowId,
            event: WindowEvent,
        ) {
            match event {
                WindowEvent::CloseRequested => event_loop.exit(),
                WindowEvent::RedrawRequested => {
                    let Some(window) = &self.window else { return };
                    let Some(surface) = &mut self.surface else {
                        return;
                    };
                    let size = window.inner_size();
                    surface
                        .resize(
                            NonZeroU32::new(size.width).unwrap(),
                            NonZeroU32::new(size.height).unwrap(),
                        )
                        .unwrap();
                    let mut buffer = surface.buffer_mut().unwrap();
                    let width = size.width as usize;
                    for (i, pixel) in buffer.iter_mut().enumerate() {
                        let x = i % width;
                        let y = i / width;
                        let v = if y < 32 { 31 } else { 11 };
                        let r = if x < 40 && y > 700 { 240 } else { v };
                        let g = if y > 700 { 240 } else { v };
                        let b = if y > 700 { 240 } else { v };
                        *pixel = (u32::from(r as u8) << 16)
                            | (u32::from(g as u8) << 8)
                            | u32::from(b as u8);
                    }
                    buffer.present().unwrap();
                }
                _ => {}
            }
        }
    }

    let event_loop = EventLoop::new()?;
    let mut app = App {
        context: None,
        window: None,
        surface: None,
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("rebind-soft is macOS-only in this probe");
}
