//! Borderless page view with direct `mouseDown:` handling.
//!
//! A local NSEvent monitor pulled in enough AppKit event machinery to push the
//! process from 18.0 MB to 21.7 MB. This subclass receives the same click with
//! no monitor and no extra window.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSEvent, NSImage, NSImageCacheMode, NSImageView, NSView};
use objc2_foundation::NSTimer;
use objc2_foundation::{MainThreadMarker, NSRect, NSString};

#[derive(Debug)]
pub struct PageIvars {
    pages: Vec<String>,
    overlays: Vec<(usize, Retained<NSImageView>)>,
    current: Cell<usize>,
}

define_class!(
    #[unsafe(super(NSImageView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PageIvars]
    pub struct PageView;

    impl PageView {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if self.ivars().pages.is_empty() {
                return;
            }
            let point = event.locationInWindow();
            let top = 760.0 - point.y;
            let current = self.ivars().current.get();
            let page = match current {
                0..=2 if (700.0..=750.0).contains(&top) => {
                    if (40.0..=125.0).contains(&point.x) {
                        Some(0)
                    } else if (140.0..=245.0).contains(&point.x) {
                        Some(1)
                    } else if (250.0..=340.0).contains(&point.x) {
                        Some(2)
                    } else {
                        None
                    }
                }
                3..=4 if (700.0..=750.0).contains(&top) => {
                    if (40.0..=125.0).contains(&point.x) {
                        Some(3)
                    } else if (130.0..=210.0).contains(&point.x) {
                        Some(4)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let Some(page) = page else {
                return;
            };
            if page == current {
                return;
            }
            self.show_page(page);
        }

        #[unsafe(method(cycle:))]
        fn cycle(&self, _timer: Option<&NSTimer>) {
            let count = self.ivars().pages.len();
            if count == 0 {
                return;
            }
            let next = (self.ivars().current.get() + 1) % count;
            self.show_page(next);
        }
    }
);

impl PageView {
    pub fn show_page(&self, page: usize) {
        let Some(path) = self.ivars().pages.get(page) else {
            return;
        };
        if page == self.ivars().current.get() {
            return;
        }
        self.setImage(None);
        objc2::rc::autoreleasepool(|_| {
            if let Some(image) =
                NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(path))
            {
                image.setCacheMode(NSImageCacheMode::Never);
                self.setImage(Some(&image));
            }
        });
        for (tag, overlay) in &self.ivars().overlays {
            overlay.setHidden(*tag != page);
        }
        self.ivars().current.set(page);
    }

    pub fn start_cycle(&self) -> Retained<NSTimer> {
        unsafe {
            msg_send![
                objc2::class!(NSTimer),
                scheduledTimerWithTimeInterval: 2.0,
                target: self,
                selector: objc2::sel!(cycle:),
                userInfo: None::<&objc2::runtime::AnyObject>,
                repeats: true
            ]
        }
    }

    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        pages: Vec<String>,
        overlays: Vec<(usize, Retained<NSImageView>)>,
    ) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(PageIvars {
            pages,
            overlays,
            current: Cell::new(0),
        });
        unsafe { msg_send![super(view), initWithFrame: frame] }
    }
}

pub fn ns_view(view: &PageView) -> &NSView {
    view
}
