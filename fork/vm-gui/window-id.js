// window-id.js <pid>: the number of an on-screen, normal-layer window that
// process owns, or nothing. Run with `osascript -l JavaScript`.
ObjC.import('CoreGraphics');
function run(argv) {
  var pid = parseInt(argv[0], 10);
  var list = ObjC.deepUnwrap(ObjC.castRefToObject(
    $.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, $.kCGNullWindowID)));
  var w = list.find(function (w) { return w.kCGWindowOwnerPID === pid && w.kCGWindowLayer === 0; });
  return w ? String(w.kCGWindowNumber) : '';
}
