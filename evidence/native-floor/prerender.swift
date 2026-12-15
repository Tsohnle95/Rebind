import AppKit
import ImageIO

let path = "/Users/tdawg/code-repositories/Rebind/evidence/f01/rebind-mouse-0.png"
let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil)!
let image = CGImageSourceCreateImageAtIndex(src, 0, [kCGImageSourceShouldCache: false] as CFDictionary)!

final class Canvas: NSView {
    var image: CGImage?
    override var isFlipped: Bool { true }
    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext, let image else { return }
        ctx.interpolationQuality = .none
        ctx.draw(image, in: NSRect(x: 0, y: 0, width: 1200, height: 760))
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1200, height: 760),
                      styleMask: .borderless, backing: .buffered, defer: false)
window.isOpaque = true
window.backgroundColor = .black
window.hasShadow = true
window.isMovableByWindowBackground = true
let canvas = Canvas(frame: NSRect(x: 0, y: 0, width: 1200, height: 760))
canvas.image = image
window.contentView = canvas
window.title = "Prerender"
if let aoc = NSScreen.screens.first(where: { $0.localizedName.contains("24G1") }) {
    let f = aoc.frame
    window.setFrame(NSRect(x: f.origin.x + 80, y: f.origin.y + f.height - 840, width: 1200, height: 760), display: true)
} else {
    window.center()
}
window.orderFront(nil)
app.run()
