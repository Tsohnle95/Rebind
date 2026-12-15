//! Display-list F01 canvas: one window backing, no page bitmap.

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class};
use objc2_app_kit::{NSCompositingOperation, NSGraphicsContext, NSImage, NSView};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGColor, CGContext, CGPath};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

#[derive(Debug)]
pub struct DisplayIvars {
    labels: Vec<(NSRect, Retained<NSImage>)>,
    body: Retained<NSImage>,
    shadow: Option<Retained<NSImage>>,
    field: Retained<NSImage>,
}

fn color(r: f64, g: f64, b: f64, a: f64) -> CFRetained<CGColor> {
    CGColor::new_srgb(r, g, b, a)
}
fn fill(rect: NSRect, c: &CGColor) {
    let Some(ctx) = NSGraphicsContext::currentContext().map(|context| context.CGContext()) else {
        return;
    };
    CGContext::set_fill_color_with_color(Some(&ctx), Some(c));
    CGContext::fill_rect(Some(&ctx), rect);
}
fn round(rect: NSRect, radius: f64, c: &CGColor) {
    let Some(ctx) = NSGraphicsContext::currentContext().map(|context| context.CGContext()) else {
        return;
    };
    let path = unsafe { CGPath::with_rounded_rect(rect, radius, radius, std::ptr::null()) };
    CGContext::set_fill_color_with_color(Some(&ctx), Some(c));
    CGContext::add_path(Some(&ctx), Some(&path));
    CGContext::fill_path(Some(&ctx));
}
fn ellipse(rect: NSRect, c: &CGColor) {
    let Some(ctx) = NSGraphicsContext::currentContext().map(|context| context.CGContext()) else {
        return;
    };
    CGContext::set_fill_color_with_color(Some(&ctx), Some(c));
    CGContext::add_ellipse_in_rect(Some(&ctx), rect);
    CGContext::fill_path(Some(&ctx));
}
fn draw(image: &NSImage, rect: NSRect) {
    unsafe {
        image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
            rect,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
            NSCompositingOperation::SourceOver,
            1.0,
            true,
            None,
        );
    }
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DisplayIvars]
    pub struct DisplayView;

    impl DisplayView {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let ink = color(0.94, 0.94, 0.95, 1.0);
            let muted = color(0.6, 0.6, 0.62, 1.0);
            let bg = color(0.043, 0.047, 0.055, 1.0);
            let rule = color(1.0, 1.0, 1.0, 0.08);
            fill(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 760.0)), &bg);
            fill(
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 32.0)),
                &color(0.12, 0.12, 0.13, 1.0),
            );
            for (i, c) in [
                color(1.0, 0.37, 0.34, 1.0),
                color(1.0, 0.74, 0.18, 1.0),
                color(0.15, 0.79, 0.25, 1.0),
            ]
            .iter()
            .enumerate()
            {
                round(
                    NSRect::new(
                        NSPoint::new(14.0 + i as f64 * 20.0, 11.0),
                        NSSize::new(10.0, 10.0),
                    ),
                    5.0,
                    c,
                );
            }
            if let Some(shadow) = &self.ivars().shadow {
                draw(
                    shadow,
                    NSRect::new(NSPoint::new(173.0, 122.0), NSSize::new(398.0, 500.0)),
                );
            }
            draw(
                &self.ivars().body,
                NSRect::new(NSPoint::new(199.5, 152.0), NSSize::new(345.0, 456.0)),
            );
            draw(
                &self.ivars().field,
                NSRect::new(NSPoint::new(784.0, 281.0), NSSize::new(376.0, 80.0)),
            );
            round(
                NSRect::new(NSPoint::new(784.0, 367.0), NSSize::new(240.0, 40.0)),
                9.0,
                &color(0.05, 0.05, 0.06, 1.0),
            );
            round(
                NSRect::new(NSPoint::new(1040.0, 367.0), NSSize::new(120.0, 40.0)),
                9.0,
                &color(0.1, 0.1, 0.11, 1.0),
            );
            round(
                NSRect::new(NSPoint::new(1126.0, 192.0), NSSize::new(34.0, 22.0)),
                11.0,
                &ink,
            );
            round(
                NSRect::new(NSPoint::new(784.0, 197.0), NSSize::new(14.0, 14.0)),
                7.0,
                &ink,
            );
            round(
                NSRect::new(NSPoint::new(879.0, 197.0), NSSize::new(14.0, 14.0)),
                7.0,
                &muted,
            );
            let swatches = [
                color(1.0, 0.38, 0.34, 1.0),
                color(1.0, 0.67, 0.32, 1.0),
                color(0.97, 0.86, 0.41, 1.0),
                color(0.47, 0.91, 0.67, 1.0),
                color(0.29, 0.78, 0.98, 1.0),
                color(0.4, 0.48, 1.0, 1.0),
            ];
            for (i, c) in swatches.iter().enumerate() {
                round(
                    NSRect::new(
                        NSPoint::new(784.0 + i as f64 * 41.0, 562.0),
                        NSSize::new(30.0, 30.0),
                    ),
                    15.0,
                    c,
                );
            }
            if let Some(ctx) = NSGraphicsContext::currentContext().map(|context| context.CGContext()) {
                CGContext::set_stroke_color_with_color(
                    Some(&ctx),
                    Some(&color(1.0, 1.0, 1.0, 0.25)),
                );
                CGContext::set_line_width(Some(&ctx), 1.0);
                CGContext::add_ellipse_in_rect(
                    Some(&ctx),
                    NSRect::new(NSPoint::new(1030.0, 562.0), NSSize::new(30.0, 30.0)),
                );
                CGContext::stroke_path(Some(&ctx));
            }
            for (i, c) in [
                color(0.95, 0.4, 0.4, 1.0),
                color(0.4, 0.85, 0.5, 1.0),
                color(0.35, 0.6, 0.95, 1.0),
            ]
            .iter()
            .enumerate()
            {
                let y = 420.0 + i as f64 * 30.0;
                round(
                    NSRect::new(NSPoint::new(808.0, y + 6.0), NSSize::new(296.0, 3.0)),
                    1.5,
                    &color(1.0, 1.0, 1.0, 0.14),
                );
                round(
                    NSRect::new(NSPoint::new(808.0, y + 6.0), NSSize::new(120.0, 3.0)),
                    1.5,
                    c,
                );
                round(
                    NSRect::new(NSPoint::new(923.0, y + 1.0), NSSize::new(12.0, 12.0)),
                    6.0,
                    &ink,
                );
            }
            fill(
                NSRect::new(NSPoint::new(784.0, 173.0), NSSize::new(376.0, 1.0)),
                &rule,
            );
            fill(
                NSRect::new(NSPoint::new(784.0, 512.0), NSSize::new(376.0, 1.0)),
                &rule,
            );
            fill(
                NSRect::new(NSPoint::new(0.0, 676.0), NSSize::new(1200.0, 1.0)),
                &rule,
            );
            round(
                NSRect::new(NSPoint::new(1050.0, 700.0), NSSize::new(110.0, 44.0)),
                22.0,
                &ink,
            );
            for (rect, image) in &self.ivars().labels {
                draw(image, *rect);
            }
        }
    }
);

impl DisplayView {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        labels: Vec<(NSRect, Retained<NSImage>)>,
        body: Retained<NSImage>,
        shadow: Option<Retained<NSImage>>,
        field: Retained<NSImage>,
    ) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(DisplayIvars {
            labels,
            body,
            shadow,
            field,
        });
        unsafe { objc2::msg_send![super(view), initWithFrame: frame] }
    }
}

pub fn ns_view(view: &DisplayView) -> &NSView {
    view
}
