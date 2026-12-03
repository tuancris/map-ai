import AppKit

let directory = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)

func color(_ rgb: UInt32) -> NSColor {
    NSColor(
        srgbRed: CGFloat((rgb >> 16) & 255) / 255,
        green: CGFloat((rgb >> 8) & 255) / 255,
        blue: CGFloat(rgb & 255) / 255,
        alpha: 1
    )
}

func drawIcon() {
    let tile = NSBezierPath(roundedRect: CGRect(x: 88, y: 88, width: 848, height: 848), xRadius: 194, yRadius: 194)
    NSGradient(starting: color(0xfa8057), ending: color(0xe44f32))?.draw(in: tile, angle: -65)

    NSColor.white.setStroke()
    let ribbon = NSBezierPath()
    ribbon.move(to: CGPoint(x: 264, y: 372))
    ribbon.curve(to: CGPoint(x: 415, y: 692), controlPoint1: CGPoint(x: 330, y: 466), controlPoint2: CGPoint(x: 374, y: 616))
    ribbon.curve(to: CGPoint(x: 447, y: 488), controlPoint1: CGPoint(x: 487, y: 826), controlPoint2: CGPoint(x: 492, y: 627))
    ribbon.curve(to: CGPoint(x: 589, y: 472), controlPoint1: CGPoint(x: 404, y: 348), controlPoint2: CGPoint(x: 507, y: 349))
    ribbon.curve(to: CGPoint(x: 748, y: 652), controlPoint1: CGPoint(x: 648, y: 563), controlPoint2: CGPoint(x: 695, y: 615))
    ribbon.lineWidth = 77
    ribbon.lineCapStyle = .round
    ribbon.stroke()

    let tail = NSBezierPath()
    tail.move(to: CGPoint(x: 663, y: 377))
    tail.curve(to: CGPoint(x: 741, y: 422), controlPoint1: CGPoint(x: 690, y: 387), controlPoint2: CGPoint(x: 716, y: 403))
    tail.lineWidth = 49
    tail.lineCapStyle = .round
    tail.stroke()
}
for size in [16, 32, 64, 128, 256, 512, 1024] {
    guard let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size,
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
    ), let context = NSGraphicsContext(bitmapImageRep: rep) else { exit(1) }
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = context
    CGRect(x: 0, y: 0, width: size, height: size).fill(using: .clear)
    (AffineTransform(scale: CGFloat(size) / 1024) as NSAffineTransform).concat()
    drawIcon()
    NSGraphicsContext.restoreGraphicsState()
    guard let png = rep.representation(using: .png, properties: [:]) else { exit(1) }
    if size < 1024 && size != 64 {
        try png.write(to: directory.appendingPathComponent("icon_\(size)x\(size).png"))
    }
    if [32, 64, 256, 512, 1024].contains(size) {
        try png.write(to: directory.appendingPathComponent("icon_\(size / 2)x\(size / 2)@2x.png"))
    }
}
