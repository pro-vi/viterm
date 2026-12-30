// drive <gui pid> <owner> <out-dir>: drives a hover preview with posted input, for run.sh. Holds Option over a
// path, moves off it, reaches into the preview, scrolls, presses, releases, keeps with Return, comes back to
// the kept window by a click, and drags an edge. Prints PASS or FAIL per check and exits with the number failed.
import AppKit
import CoreGraphics

let guiPid = pid_t(CommandLine.arguments[1])!
let owner = CommandLine.arguments[2]
let out = CommandLine.arguments[3]
var failed = 0
// The terminal reads Option only with the left-key device bit beside it (`key_modifiers`, window/src/os/macos/window.rs).
let alt = CGEventFlags(rawValue: CGEventFlags.maskAlternate.rawValue | 0x20)
let source = CGEventSource(stateID: .hidSystemState)
let clock: DateFormatter = { let f = DateFormatter(); f.dateFormat = "HH:mm:ss.SSS"; return f }()

func note(_ text: String) { print("\(clock.string(from: Date())) \(text)"); fflush(stdout) }
func check(_ ok: Bool, _ what: String, _ detail: String = "") {
    if !ok { failed += 1 }
    note("\(ok ? "PASS" : "FAIL") \(what)\(detail.isEmpty ? "" : " [\(detail)]")")
}
func pause(_ seconds: Double) { usleep(useconds_t(seconds * 1_000_000)) }

struct Win { let id: Int; let pid: pid_t; let owner: String; let layer: Int; let bounds: CGRect }
func windows() -> [Win] {
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    return list.compactMap { w in
        guard let box = w[kCGWindowBounds as String], let bounds = CGRect(dictionaryRepresentation: box as! CFDictionary),
              let id = w[kCGWindowNumber as String] as? Int, let pid = w[kCGWindowOwnerPID as String] as? Int,
              (w[kCGWindowAlpha as String] as? Double ?? 1) > 0 else { return nil }
        return Win(id: id, pid: pid_t(pid), owner: w[kCGWindowOwnerName as String] as? String ?? "",
                   layer: w[kCGWindowLayer as String] as? Int ?? 0, bounds: bounds)
    }
}
func previews() -> [Win] { windows().filter { $0.owner == owner && $0.bounds.width > 100 } }
func terminal() -> Win? { windows().first { $0.pid == guiPid && $0.layer == 0 } }
func awaitPreview(_ present: Bool, within seconds: Double) -> Win? {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end {
        let found = previews().first
        if (found != nil) == present { return found }
        pause(0.05)
    }
    return previews().first
}
func shell(_ path: String, _ arguments: [String]) -> String {
    let process = Process(), pipe = Pipe()
    process.executableURL = URL(fileURLWithPath: path); process.arguments = arguments
    process.standardOutput = pipe; process.standardError = FileHandle.nullDevice
    try? process.run(); process.waitUntilExit()
    return String(data: pipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
}
func front() -> String {
    let asn = shell("/usr/bin/lsappinfo", ["front"]).trimmingCharacters(in: .whitespacesAndNewlines)
    let info = shell("/usr/bin/lsappinfo", ["info", "-only", "name", asn])
    return info.split(separator: "=").last.map { $0.trimmingCharacters(in: CharacterSet(charactersIn: "\" \n")) } ?? info
}
func picture(_ window: Win, _ name: String) -> Data? {
    let path = "\(out)/\(name).png"
    _ = shell("/usr/sbin/screencapture", ["-x", "-o", "-l\(window.id)", path])
    guard let data = FileManager.default.contents(atPath: path), let rep = NSBitmapImageRep(data: data),
          let bytes = rep.bitmapData else { return nil }
    return Data(bytes: bytes, count: rep.bytesPerRow * rep.pixelsHigh)
}

var pointer = CGEvent(source: nil)!.location
func post(_ event: CGEvent?, _ flags: CGEventFlags) {
    guard let event else { fatalError("no event") }
    event.flags = flags
    event.post(tap: .cghidEventTap)
}
func mouse(_ type: CGEventType, _ point: CGPoint, _ flags: CGEventFlags) {
    post(CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: point, mouseButton: .left), flags)
}
func move(to point: CGPoint, _ flags: CGEventFlags, type: CGEventType = .mouseMoved, steps: Int = 16) {
    let from = pointer
    for i in 1...steps {
        let t = CGFloat(i) / CGFloat(steps)
        mouse(type, CGPoint(x: from.x + (point.x - from.x) * t, y: from.y + (point.y - from.y) * t), flags)
        usleep(12_000)
    }
    pointer = point
}
func option(_ down: Bool) {
    let event = CGEvent(keyboardEventSource: source, virtualKey: 58, keyDown: down)
    post(event, down ? alt : [])
    pause(0.05)
}
func key(_ code: CGKeyCode, _ flags: CGEventFlags) {
    post(CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: true), flags)
    pause(0.03)
    post(CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: false), flags)
}
func click(_ point: CGPoint, _ flags: CGEventFlags) {
    move(to: point, flags)
    mouse(.leftMouseDown, point, flags); pause(0.05); mouse(.leftMouseUp, point, flags)
}
func scroll(_ lines: Int32, _ flags: CGEventFlags) {
    post(CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 1, wheel1: lines, wheel2: 0, wheel3: 0), flags)
}
/// A point in the window that it is frontmost at. Another program's alert can cover part of the screen, and a
/// press there would go to the alert. The system's full-screen layers above every window take no input.
func clearSpot(in window: Win) -> CGPoint {
    let box = window.bounds
    let layers: Set<String> = ["Dock", "Notification Center", "Window Server", "Control Center"]
    let spots = [CGPoint(x: box.minX + 40, y: box.midY), CGPoint(x: box.maxX - 40, y: box.midY), CGPoint(x: box.midX, y: box.maxY - 40)]
    return spots.first { spot in
        windows().first { $0.bounds.contains(spot) && !layers.contains($0.owner) }?.id == window.id
    } ?? spots[0]
}
func hold(over path: CGPoint) -> Win? {
    move(to: path, [])
    option(true)
    move(to: CGPoint(x: path.x + 6, y: path.y), alt, steps: 4)
    return awaitPreview(true, within: 10)
}

guard let term = terminal() else { note("FAIL no terminal window"); exit(99) }
let screen = CGDisplayBounds(CGMainDisplayID())
note("terminal \(term.bounds) screen \(screen) front \(front())")
let path = CGPoint(x: term.bounds.minX + 140, y: term.bounds.minY + 50)

// 1. Hold, leave the path, reach in.
click(CGPoint(x: term.bounds.minX + 140, y: term.bounds.maxY - 30), [])
pause(0.3)
guard let shown = hold(over: path) else {
    check(false, "holding Option over the path shows a preview", "windows: \(windows().map { "\($0.owner) \($0.bounds)" })")
    option(false); exit(Int32(failed))
}
check(true, "holding Option over the path shows a preview", "\(shown.bounds)")
check(!shown.bounds.contains(path), "the preview is clear of the pointer")
let blank = [CGPoint(x: term.bounds.minX + 140, y: term.bounds.maxY - 30), CGPoint(x: term.bounds.maxX - 60, y: term.bounds.maxY - 30),
             CGPoint(x: term.bounds.maxX - 60, y: term.bounds.minY + 320)].first { !shown.bounds.insetBy(dx: -12, dy: -12).contains($0) } ?? path
move(to: blank, alt)
pause(0.8)
check(previews().count == 1, "the preview stays when the pointer leaves the path", "pointer \(blank)")
let inside = clearSpot(in: shown)
note("MARK inside-begin")
move(to: inside, alt, steps: 30)
for step in 0..<20 { move(to: CGPoint(x: inside.x + CGFloat(step % 2 == 0 ? 8 : -8), y: inside.y), alt, steps: 2) }
pause(0.5)
note("MARK inside-end")
check(previews().count == 1, "the preview stays with the pointer inside it")
check(front() == "wezterm-gui", "the terminal is still the front app with the pointer inside", front())

// 2. Scroll, with Option still held.
let before = picture(shown, "scroll-before")
for _ in 0..<4 { scroll(-6, alt); pause(0.08) }
pause(0.8)
let after = picture(shown, "scroll-after")
check(before != nil && after != nil && before != after, "a scroll with Option held moves the preview's text")
check(previews().count == 1, "the preview stays after the scroll")

// 3. Click in it.
mouse(.leftMouseDown, inside, alt); pause(0.05); mouse(.leftMouseUp, inside, alt)
pause(0.5)
check(previews().count == 1, "the preview stays after a click in it")
check(front() == "wezterm-gui", "the terminal is still the front app after a click in the preview", front())

// 4. Release.
option(false)
check(awaitPreview(false, within: 2) == nil, "releasing Option closes the preview, so the terminal still had the keyboard")

// 5. Hold again and keep with Return.
pause(0.5)
if let again = hold(over: path) {
    pause(0.3)
    key(36, alt)
    pause(0.2)
    option(false)
    pause(1.5)
    let kept = previews().first
    check(kept != nil, "Return keeps the preview after Option is released")
    check(front() == owner, "the kept window's app is in front", front())
    click(blank, [])
    pause(0.8)
    check(front() == "wezterm-gui", "a click on the terminal brings it forward", front())
    check(previews().count == 1, "the kept window stays on screen behind another app")
    if let kept = previews().first {
        // Behind the terminal now, so press a part of it the terminal does not cover.
        click(clearSpot(in: kept), [])
        pause(1.0)
        key(53, [])
        pause(1.0)
        check(previews().isEmpty, "a click on the kept window gives it the keyboard: Escape then closes it", "front \(front())")
        previews().forEach { kill($0.pid, SIGTERM) }
        pause(0.8)
    }
    _ = again
} else {
    check(false, "a second hold shows a preview")
}

// 6. Hold again and drag one edge.
click(blank, [])
pause(0.5)
if let third = hold(over: path) {
    let box = third.bounds
    let right = box.maxX + 90 < screen.maxX
    let from = CGPoint(x: right ? box.maxX - 2 : box.minX + 2, y: box.midY)
    let to = CGPoint(x: from.x + (right ? 60 : -60), y: from.y)
    move(to: from, alt)
    pause(0.2)
    mouse(.leftMouseDown, from, alt); pause(0.1)
    move(to: to, alt, type: .leftMouseDragged, steps: 20)
    pause(0.1)
    mouse(.leftMouseUp, to, alt)
    pause(0.5)
    if let now = previews().first?.bounds {
        let fixed = right ? abs(now.minX - box.minX) < 1 : abs(now.maxX - box.maxX) < 1
        check(now.width > box.width + 40 && fixed, "dragging one edge with Option held moves only that edge",
              "\(right ? "right" : "left") edge: \(box) -> \(now)")
    } else {
        check(false, "the preview stays during an edge drag")
    }
    option(false)
    check(awaitPreview(false, within: 2) == nil, "releasing Option closes the resized preview")
} else {
    check(false, "a third hold shows a preview")
    option(false)
}
note("done, \(failed) failed")
exit(Int32(failed))
