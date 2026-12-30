// cover.m: an opaque window over the whole screen, in front of all others, so that macOS counts what lies behind it as not visible
#import <Cocoa/Cocoa.h>
int main(int argc, char **argv) { @autoreleasepool {
  [NSApplication sharedApplication]; [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
  NSWindow *w = [[NSWindow alloc] initWithContentRect:NSScreen.mainScreen.frame styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
  w.opaque = YES; w.backgroundColor = NSColor.grayColor; [w setFrame:NSScreen.mainScreen.frame display:YES]; [w makeKeyAndOrderFront:nil]; [NSApp activateIgnoringOtherApps:YES];
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, atoi(argv[1]) * NSEC_PER_SEC), dispatch_get_main_queue(), ^{ exit(0); }); [NSApp run]; } }
