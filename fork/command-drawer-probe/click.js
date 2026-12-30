// click.js <x> <y>: a left click at a screen point.
function run(argv) {
  ObjC.import('CoreGraphics'); ObjC.import('Foundation');
  const at = $.CGPointMake(+argv[0], +argv[1]);
  for (const type of [$.kCGEventMouseMoved, $.kCGEventLeftMouseDown, $.kCGEventLeftMouseUp]) {
    $.CGEventPost($.kCGHIDEventTap, $.CGEventCreateMouseEvent(null, type, at, $.kCGMouseButtonLeft));
    $.NSThread.sleepForTimeInterval(0.15);
  }
}
