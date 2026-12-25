// wheel.js <x> <y>: one notch of the wheel upwards at a screen point.
function run(argv) {
  ObjC.import('CoreGraphics'); ObjC.import('Foundation');
  const post = event => { $.CGEventPost($.kCGHIDEventTap, event); $.NSThread.sleepForTimeInterval(0.15); };
  const at = $.CGPointMake(+argv[0], +argv[1]);
  post($.CGEventCreateMouseEvent(null, $.kCGEventMouseMoved, at, $.kCGMouseButtonLeft));
  post($.CGEventCreateScrollWheelEvent2(null, $.kCGScrollEventUnitLine, 1, 1, 0, 0));
}
