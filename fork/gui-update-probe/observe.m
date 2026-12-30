// Run inside the checks VM only, for the disposable windows opened by probe.py.
#import <Cocoa/Cocoa.h>
#import <Carbon/Carbon.h>
#include <stdlib.h>
#include <fcntl.h>
extern int CGSMainConnectionID(void);
extern uint64_t CGSGetActiveSpace(int);
extern CFArrayRef CGSCopySpacesForWindows(int,int,CFArrayRef);

static NSDictionary *snapshot(int pid) {
    NSArray *list=CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionAll,kCGNullWindowID));
    NSMutableDictionary *views=[NSMutableDictionary new];
    for (NSDictionary *info in list) {
        if ([info[@"kCGWindowOwnerPID"] intValue]!=pid || [info[@"kCGWindowLayer"] intValue]!=0)continue;
        NSNumber *wid=info[@"kCGWindowNumber"];
        NSArray *spaces=CFBridgingRelease(CGSCopySpacesForWindows(CGSMainConnectionID(),7,(__bridge CFArrayRef)@[wid]));
        if (spaces.count!=1) continue;
        NSDictionary *frame=info[@"kCGWindowBounds"];
        views[wid.stringValue]=@{@"space":spaces.firstObject,@"width":frame[@"Width"],@"height":frame[@"Height"],
            @"x":frame[@"X"],@"y":frame[@"Y"],@"visible":@([info[@"kCGWindowIsOnscreen"]boolValue])};
    }
    CGRect display=CGDisplayBounds(CGMainDisplayID());
    return @{@"active":@(CGSGetActiveSpace(CGSMainConnectionID())),
             @"screen":@[@(display.size.width),@(display.size.height)],
             @"front":@(NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier==pid),@"windows":views};
}

static NSDictionary *compare(NSString *a, NSString *b) {
    NSBitmapImageRep *left=[[NSBitmapImageRep alloc] initWithData:[NSData dataWithContentsOfFile:a]];
    NSBitmapImageRep *right=[[NSBitmapImageRep alloc] initWithData:[NSData dataWithContentsOfFile:b]];
    if (!left || !right || !left.bitmapData || !right.bitmapData ||
        left.pixelsHigh!=right.pixelsHigh || left.pixelsWide!=right.pixelsWide ||
        left.bitsPerPixel!=right.bitsPerPixel || left.bitsPerSample!=8 ||
        left.bitsPerPixel%8 || left.isPlanar || right.isPlanar) return nil;
    size_t channel=left.bitsPerPixel/8,changed=0,ink=0;
    const size_t width=left.pixelsWide, height=left.pixelsHigh;
    size_t x0=width,y0=height,x1=0,y1=0;
    int peak=0;
    for (size_t y=0;y<height;y++) {
        uint8_t *p=left.bitmapData+y*left.bytesPerRow,*q=right.bitmapData+y*right.bytesPerRow;
        for(size_t x=0;x<width;x++) {
            if(memcmp(p+x*channel,q+x*channel,channel)!=0) {
                ++changed;
                x0=MIN(x0,x);y0=MIN(y0,y);x1=MAX(x1,x);y1=MAX(y1,y);
                for(size_t i=0;i<channel;i++) {
                    int diff=abs((int)p[x*channel+i]-(int)q[x*channel+i]);
                    peak=MAX(peak,diff);
                }
            }
            ink+=memcmp(q+x*channel,q,channel)!=0;
        }
    }
    return @{@"changed":@(changed),@"pixels":@(width*height),@"ink":@(ink),@"peak":@(peak),@"bounds":changed ? @[@(x0),@(y0),@(x1),@(y1)] : @[]};
}

// Locate the six saturated fills in a synthetic tab row, independent of
// scale and of the coordinates the program reported as its hit regions.
static NSDictionary *fills(NSString *file) {
    NSBitmapImageRep *image = [[NSBitmapImageRep alloc] initWithData:[NSData dataWithContentsOfFile:file]];
    if (!image || image.bitsPerSample != 8 || image.isPlanar ||
        (image.samplesPerPixel != 3 && image.samplesPerPixel != 4)) return nil;
    const NSInteger height = image.pixelsHigh, width = image.pixelsWide;
    typedef struct { NSInteger x0, x1, y0, y1, samples; } Bounds;
    Bounds boxes[7] = {0};
    for (int i = 1; i <= 6; i++) boxes[i] = (Bounds){width,0,height,0,0};
    for (NSInteger y = 0; y < height; ++y) {
        for (NSInteger x = 0; x < width; ++x) {
            NSUInteger px[4];
            [image getPixel:px atX:x y:y];
            int index = 0;
            for (int i = 0; i < 3; i++) {
                if (px[i] > 185) index |= 1 << i;
                else if (px[i] > 95) { index = 0; break; }
            }
            if (index < 1 || index > 6) continue;
            Bounds *b = &boxes[index];
            ++b->samples;
            b->x0 = MIN(x, b->x0); b->y0 = MIN(y, b->y0);
            b->x1 = MAX(x, b->x1); b->y1 = MAX(y, b->y1);
        }
    }
    NSMutableArray *items = [NSMutableArray new];
    for (int i = 1; i <= 6; i++) {
        Bounds b = boxes[i];
        [items addObject:@[@(b.x0), @(b.y0), @(b.x1), @(b.y1), @(b.samples)]];
    }
    return @{@"width":@(width), @"height":@(height), @"boxes":items};
}

// Move the test desktop away deliberately. Never involve an existing app.
static void runFor(double seconds) {
    NSDate *end=[NSDate dateWithTimeIntervalSinceNow:seconds];
    while (end.timeIntervalSinceNow>0) {
        @autoreleasepool {
            NSEvent *event=[NSApp nextEventMatchingMask:NSEventMaskAny
                untilDate:[NSDate dateWithTimeIntervalSinceNow:0.015]
                inMode:NSDefaultRunLoopMode dequeue:YES];
            if(event)[NSApp sendEvent:event];
            [NSApp updateWindows];
        }
    }
}

static int companion(int original) {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    [NSApp finishLaunching];
    NSWindow *w=[[NSWindow alloc] initWithContentRect:NSMakeRect(80,80,450,310)
        styleMask:(NSWindowStyleMaskTitled|NSWindowStyleMaskResizable)
        backing:NSBackingStoreBuffered defer:NO];
    w.collectionBehavior=NSWindowCollectionBehaviorFullScreenPrimary;
    w.releasedWhenClosed=NO;
    [NSApp activateIgnoringOtherApps:YES];
    [w makeKeyAndOrderFront:nil];
    NSDate *deadline=[NSDate dateWithTimeIntervalSinceNow:8];
    while ((!NSApp.active || !w.keyWindow || !w.onActiveSpace) && deadline.timeIntervalSinceNow>0) {
        runFor(.05);
    }
    if (!w.onActiveSpace || !NSApp.active || !w.keyWindow) return 4;
    __block BOOL entered=NO;
    NSNotificationCenter *center=NSNotificationCenter.defaultCenter;
    id listener=[center addObserverForName:NSWindowDidEnterFullScreenNotification object:w
        queue:nil usingBlock:^(NSNotification *note){ entered=YES; }];
    [w toggleFullScreen:nil];
    while (!entered && deadline.timeIntervalSinceNow>0) runFor(.05);
    [center removeObserver:listener];
    if (!entered || !NSEqualRects(w.frame,w.screen.frame)) return 4;
    NSRunningApplication *target=[NSRunningApplication runningApplicationWithProcessIdentifier:original];
    if(!target || !w.keyWindow || !NSApp.active)return 4;
    puts("ready");fflush(stdout);
    int file=fileno(stdin);
    int current=fcntl(file,F_GETFL,0);
    fcntl(file,F_SETFL,current|O_NONBLOCK);
    char c;
    while(read(file,&c,1)<0 && errno==EAGAIN)runFor(.05);
    [NSApp yieldActivationToApplication:target];
    [target activateFromApplication:NSRunningApplication.currentApplication options:0];
    runFor(1.2);
    [w close];
    return 0;
}

// The checks VM has U.S. and Simplified Pinyin enabled. Never enable
// another input method, and switch only between those shown by the guest.
static const char *keyboardID(TISInputSourceRef src) {
    NSString *key = (__bridge NSString *)TISGetInputSourceProperty(src, kTISPropertyInputSourceID);
    if ([key isEqualToString:@"com.apple.keylayout.US"]) return "us";
    if ([key isEqualToString:@"com.apple.keylayout.ABC"]) return "abc";
    if ([key isEqualToString:@"com.apple.inputmethod.SCIM.ITABC"]) return "pinyin";
    return "other";
}

static int keyboard(const char *requested) {
    [NSApplication sharedApplication];
    TISInputSourceRef prior = TISCopyCurrentKeyboardInputSource();
    if (!prior) return 3;
    const char *old = keyboardID(prior);
    CFRelease(prior);
    if (!requested) {
        puts(old);
        return 0;
    }
    if (!strcmp(requested,old)) return 0;
    if (!strcmp(old,"other")) return 4;
    for (id value in CFBridgingRelease(TISCreateInputSourceList(NULL, false))) {
        TISInputSourceRef src = (__bridge TISInputSourceRef)value;
        if (strcmp(keyboardID(src),requested)) continue;
        if (TISSelectInputSource(src) != noErr) return 5;
        for (int i=0; i<60; ++i) {
            runFor(.05);
            TISInputSourceRef next = TISCopyCurrentKeyboardInputSource();
            if (!next) continue;
            bool selected = !strcmp(requested,keyboardID(next));
            CFRelease(next);
            if (selected) return 0;
        }
        return 6;
    }
    return 7;
}

static NSNumber *frontWindow(pid_t pid) {
    if (NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != pid) return nil;
    NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
    for (NSDictionary *w in windows) {
        if ([w[@"kCGWindowOwnerPID"] intValue] == pid && [w[@"kCGWindowLayer"] intValue] == 0) return w[@"kCGWindowNumber"];
    }
    return nil;
}

static int pointer(pid_t pid, char **args) {
    NSNumber *front = frontWindow(pid);
    if (!front || front.intValue != atoi(args[0])) return 3;
    CGRect bounds;
    NSDictionary *w = snapshot(pid)[@"windows"][front.stringValue];
    if (!w) return 4;
    bounds = CGRectMake([w[@"x"] doubleValue], [w[@"y"] doubleValue],
                        [w[@"width"] doubleValue], [w[@"height"] doubleValue]);
    CGPoint point = CGPointMake(bounds.origin.x+atof(args[2]),bounds.origin.y+atof(args[3]));
    if (!CGRectContainsPoint(bounds,point)) return 5;
    CGEventType type;
    if (!strcmp(args[1],"move")) type=kCGEventMouseMoved;
    else if (!strcmp(args[1],"down")) type=kCGEventLeftMouseDown;
    else if (!strcmp(args[1],"right-down")) type=kCGEventRightMouseDown;
    else if (!strcmp(args[1],"right-up")) type=kCGEventRightMouseUp;
    else if (!strcmp(args[1],"drag")) type=kCGEventLeftMouseDragged;
    else if (!strcmp(args[1],"up")) type=kCGEventLeftMouseUp;
    else return 6;
    CGMouseButton button = type==kCGEventRightMouseDown || type==kCGEventRightMouseUp
        ? kCGMouseButtonRight : kCGMouseButtonLeft;
    CGEventRef event = CGEventCreateMouseEvent(NULL,type,point,button);
    if (!event) return 7;
    CGEventSetFlags(event,strtoull(args[4],NULL,10));
    CGEventSetIntegerValueField(event,kCGMouseEventClickState,1);
    CGEventSetIntegerValueField(event,kCGMouseEventWindowUnderMousePointer,front.intValue);
    CGEventSetIntegerValueField(event,kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent,front.intValue);
    // Keep the sender alive until the session observes the edge. Posting can
    // return before the button state changes. Never inject the event twice.
    bool down = type == kCGEventLeftMouseDown || type == kCGEventRightMouseDown;
    bool edge = down || type == kCGEventLeftMouseUp || type == kCGEventRightMouseUp;
    CGEventSourceStateID session = kCGEventSourceStateCombinedSessionState;
    uint32_t before = edge ? CGEventSourceCounterForEventType(session, type) : 0;
    CGEventPost(kCGHIDEventTap,event);
    CFRelease(event);
    if (edge) {
        // The caller bounds this entire command to seven seconds.
        NSTimeInterval end = NSProcessInfo.processInfo.systemUptime + 6;
        while (CGEventSourceCounterForEventType(session, type) == before ||
               CGEventSourceButtonState(session, button) != down) {
            if (NSProcessInfo.processInfo.systemUptime >= end) {
                fprintf(stderr, "Session did not receive mouse %s\n", args[1]);
                return 8;
            }
            usleep(1000);
        }
    }
    return 0;
}

static int postKeys(int pid, int count, char **args, bool session) {
    if (pid < 2 || count < 1) return 2;
    CGEventSourceRef source=CGEventSourceCreate(kCGEventSourceStatePrivate);
    if (!source) return 3;
    for (int i=0; i<count; i++) {
        unsigned code=0,down=0,flags=0,repeat=0;
        if (sscanf(args[i],"%u/%u/%u/%u",&code,&down,&flags,&repeat)<2) return 2;
        CGEventRef event=CGEventCreateKeyboardEvent(source,code,down!=0);
        if (!event) return 4;
        CGEventSetFlags(event,flags);
        if (repeat) CGEventSetIntegerValueField(event,kCGKeyboardEventAutorepeat,1);
        if (session) {
            if (!frontWindow(pid)) return 5;
            CGEventPost(kCGHIDEventTap,event);
        } else CGEventPostToPid(pid,event);
        CFRelease(event);
        usleep(45000);
    }
    CFRelease(source);
    return 0;
}

int main(int argc,char **argv) {
    @autoreleasepool {
        if(!getenv("CHECKS_VM") || strcmp(getenv("CHECKS_VM"),"1"))return 2;
        if((argc==2 || argc==3) && !strcmp(argv[1],"keyboard"))return keyboard(argc==3 ? argv[2] : NULL);
        if(argc==3 && !strcmp(argv[1],"button")) {
            if(!frontWindow(atoi(argv[2])))return 3;
            printf("%d\n",(NSEvent.pressedMouseButtons & 1) ? 1 : 0);
            return 0;
        }
        if(argc==3 && !strcmp(argv[1],"front")) {
            NSNumber *number=frontWindow(atoi(argv[2]));
            if(!number)return 3;
            printf("%d\n",number.intValue);
            return 0;
        }
        if(argc==8 && !strcmp(argv[1],"front-pointer"))return pointer(atoi(argv[2]),argv+3);
        NSDictionary *result;
        if(argc>=4 && !strcmp(argv[1],"keys"))return postKeys(atoi(argv[2]),argc-3,argv+3,false);
        if(argc>=4 && !strcmp(argv[1],"front-keys"))return postKeys(atoi(argv[2]),argc-3,argv+3,true);
        if(argc==3 && !strcmp(argv[1],"fills"))result=fills(@(argv[2]));
        else if(argc==3 && !strcmp(argv[1],"hold"))return companion(atoi(argv[2]));
        else if(argc==2)result=snapshot(atoi(argv[1]));
        else if(argc==3)result=compare(@(argv[1]),@(argv[2]));
        else return 2;
        if(!result)return 3;
        NSData *json=[NSJSONSerialization dataWithJSONObject:result options:0 error:nil];
        if(!json)return 4;
        fwrite(json.bytes,1,json.length,stdout);
    }
    return 0;
}
