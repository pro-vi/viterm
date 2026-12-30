// bounds.js <pid>: "x y width height" of the process's window, in points.
function run(argv) {
  ObjC.import('CoreGraphics');
  const list = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, 0)));
  const w = list.find(w => w.kCGWindowOwnerPID === +argv[0] && w.kCGWindowLayer === 0);
  const b = w && w.kCGWindowBounds;
  return b ? [b.X, b.Y, b.Width, b.Height].join(' ') : '';
}
