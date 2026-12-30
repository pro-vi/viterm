// Activation can succeed without giving the window keyboard focus.
ObjC.import('AppKit')
ObjC.import('CoreGraphics')

function run(args) {
  const vm = $.NSProcessInfo.processInfo.environment.objectForKey('CHECKS_VM')
  if (ObjC.unwrap(vm) !== '1') throw Error('checks VM only')
  const pid = Number(args[0])
  if (!(pid > 1)) throw Error('missing GUI pid')
  const deadline = Date.now() + 80000
  let activated = false
  while (Date.now() < deadline) {
    $.NSThread.sleepForTimeInterval(0.1)
    const windows = ObjC.deepUnwrap(ObjC.castRefToObject(
      $.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, $.kCGNullWindowID)))
    const target = windows.find(w => w.kCGWindowOwnerPID === pid && w.kCGWindowLayer === 0)
    if (!target) continue
    if (!activated) {
      const app = $.NSRunningApplication.runningApplicationWithProcessIdentifier(pid)
      activated = app.activateWithOptions(3)
      continue
    }
    const b = target.kCGWindowBounds
    const x = b.X + b.Width / 2, y = b.Y + b.Height / 2
    const front = windows.find(w => {
      const r = w.kCGWindowBounds
      return w.kCGWindowLayer === 0 && x >= r.X && x < r.X + r.Width &&
        y >= r.Y && y < r.Y + r.Height
    })
    if (front !== target) continue
    for (const type of [$.kCGEventMouseMoved, $.kCGEventLeftMouseDown, $.kCGEventLeftMouseUp]) {
      const mouse = $.CGEventCreateMouseEvent(null, type, $.CGPointMake(x, y), $.kCGMouseButtonLeft)
      $.CGEventSetFlags(mouse, 0)
      $.CGEventPost($.kCGHIDEventTap, mouse)
      $.NSThread.sleepForTimeInterval(0.1)
    }
    while (Date.now() < deadline) {
      if ($.NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier === pid) return
      $.NSThread.sleepForTimeInterval(0.1)
    }
  }
  throw Error('could not focus guest window')
}
