import AppKit

let bounds = NSRect(x: 0, y: 0, width: 600, height: 330)
let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: 600, pixelsHigh: 330,
    bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)

NSColor(srgbRed: 0.982, green: 0.976, blue: 0.964, alpha: 1).setFill()
bounds.fill()

func centered(_ title: String, y: CGFloat, font: NSFont, color: NSColor) {
    let text = NSAttributedString(string: title, attributes: [.font: font, .foregroundColor: color])
    text.draw(at: NSPoint(x: (bounds.width - text.size().width) / 2, y: y))
}

centered("Cài Map AI", y: 247, font: .systemFont(ofSize: 29, weight: .semibold), color: NSColor(white: 0.19, alpha: 1))
centered("Kéo ứng dụng vào Applications", y: 218, font: .systemFont(ofSize: 14), color: NSColor(white: 0.39, alpha: 1))

let arrow = NSBezierPath()
arrow.move(to: NSPoint(x: 265, y: 154))
arrow.line(to: NSPoint(x: 335, y: 154))
arrow.move(to: NSPoint(x: 322, y: 165))
arrow.line(to: NSPoint(x: 335, y: 154))
arrow.line(to: NSPoint(x: 322, y: 143))
arrow.lineWidth = 2.5
arrow.lineCapStyle = .round
arrow.lineJoinStyle = .round
NSColor(srgbRed: 0.80, green: 0.32, blue: 0.20, alpha: 1).setStroke()
arrow.stroke()

NSGraphicsContext.restoreGraphicsState()
let data = rep.representation(using: .png, properties: [:])!
try data.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
