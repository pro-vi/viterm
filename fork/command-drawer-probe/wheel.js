// wheel.js <x> <y>: one notch of the wheel upwards at a screen point. A wheel event carries the place the
// pointer has when it is made, so this waits until the pointer is there, and prints an error if it never is.
function run(argv) {
  ObjC.import('CoreGraphics'); ObjC.import('Foundation');
  const at = $.CGPointMake(+argv[0], +argv[1]);
  const away = () => { const p = $.CGEventGetLocation($.CGEventCreate(null)); return Math.abs(p.x - at.x) + Math.abs(p.y - at.y) > 2; };
  let left = 100;
  do {
    if (left-- === 0) return 'the pointer did not reach ' + argv.join(' ');
    $.CGEventPost($.kCGHIDEventTap, $.CGEventCreateMouseEvent(null, $.kCGEventMouseMoved, at, $.kCGMouseButtonLeft));
    $.NSThread.sleepForTimeInterval(0.15);
  } while (away());
  $.CGEventPost($.kCGHIDEventTap, $.CGEventCreateScrollWheelEvent2(null, $.kCGScrollEventUnitLine, 1, 1, 0, 0));
  $.NSThread.sleepForTimeInterval(0.15);
}
