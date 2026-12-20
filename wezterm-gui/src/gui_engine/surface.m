// The owner registers a receive-only rendezvous for the lifetime of a single
// renderer. No task-wide inherited ports or globally addressable IOSurfaces.
#import <Foundation/Foundation.h>
#import <Security/Security.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <servers/bootstrap.h>
#import <mach/mach.h>
#import <bsm/libbsm.h>

typedef struct {
    mach_msg_header_t header;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t surface;
    uint64_t serial;
} ImageMessage;

uint32_t gui_listen(char *label, size_t capacity) {
    @autoreleasepool {
        mach_port_t port = MACH_PORT_NULL;
        if (mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &port))
            return MACH_PORT_NULL;
        int len = snprintf(label,capacity,"org.wezfurlong.gui.%s",NSUUID.UUID.UUIDString.UTF8String);
        if (len < 0 || (size_t)len >= capacity ||
            mach_port_insert_right(mach_task_self(),port,port,MACH_MSG_TYPE_MAKE_SEND) ||
            bootstrap_register(bootstrap_port,label,port)) {
            mach_port_destroy(mach_task_self(),port);
            return MACH_PORT_NULL;
        }
        return port;
    }
}

void gui_stop_listening(uint32_t port) {
    mach_port_destroy(mach_task_self(),port);
}

uint32_t gui_connect(const char *label) {
    mach_port_t send = MACH_PORT_NULL;
    return bootstrap_look_up(bootstrap_port,label,&send) ? MACH_PORT_NULL : send;
}

void gui_disconnect(uint32_t port) {
    mach_port_deallocate(mach_task_self(),port);
}

bool gui_send_image(uint32_t port, IOSurfaceRef image, uint64_t serial) {
    ImageMessage msg = {0};
    msg.header.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND,0) | MACH_MSGH_BITS_COMPLEX;
    msg.header.msgh_remote_port = port;
    msg.header.msgh_size = sizeof(msg);
    msg.header.msgh_id = 1;
    msg.body.msgh_descriptor_count = 1;
    msg.surface.name = IOSurfaceCreateMachPort(image);
    if (!MACH_PORT_VALID(msg.surface.name)) return false;
    msg.surface.disposition = MACH_MSG_TYPE_MOVE_SEND;
    msg.surface.type = MACH_MSG_PORT_DESCRIPTOR;
    msg.serial = serial;
    if (mach_msg(&msg.header,MACH_SEND_MSG | MACH_SEND_TIMEOUT,sizeof(msg),0,0,0,0)) {
        mach_port_deallocate(mach_task_self(),msg.surface.name);
        return false;
    }
    return true;
}

IOSurfaceRef gui_receive_image(uint32_t port, pid_t pid, uint64_t serial,
                              uint32_t width, uint32_t height) {
    struct {
        ImageMessage message;
        mach_msg_max_trailer_t trailer;
    } rx = {0};
    ImageMessage *msg = &rx.message;
    // The child sends the right before announcing completion on the socket.
    // Never block the event loop on a missing surface.
    int options = MACH_RCV_MSG | MACH_RCV_TIMEOUT |
          MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0) |
          MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT);
    if (mach_msg(&msg->header,options,0,sizeof(rx),port,0,0)) return NULL;
    IOSurfaceRef image = NULL;
    mach_msg_audit_trailer_t *audit = (mach_msg_audit_trailer_t *)
        ((char *)msg + sizeof(ImageMessage));
    if (msg->header.msgh_size == sizeof(ImageMessage) &&
        msg->header.msgh_id == 1 &&
        (msg->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) &&
        msg->body.msgh_descriptor_count == 1 &&
        msg->surface.type == MACH_MSG_PORT_DESCRIPTOR &&
        msg->surface.disposition == MACH_MSG_TYPE_PORT_SEND &&
        audit->msgh_trailer_size >= sizeof(*audit) &&
        audit_token_to_pid(audit->msgh_audit) == pid && msg->serial == serial) {
        image = IOSurfaceLookupFromMachPort(msg->surface.name);
    }
    mach_msg_destroy(&msg->header);
    if (image && (IOSurfaceGetWidth(image) != width || IOSurfaceGetHeight(image) != height ||
                  IOSurfaceGetPixelFormat(image) != 'BGRA' ||
                  IOSurfaceGetBytesPerElement(image) != 4 ||
                  IOSurfaceGetPlaneCount(image) != 0 ||
                  IOSurfaceGetBytesPerRow(image) < 4ULL * width ||
                  IOSurfaceGetAllocSize(image) / height < IOSurfaceGetBytesPerRow(image))) {
        CFRelease(image);
        return NULL;
    }
    return image;
}

IOSurfaceRef gui_new_image(uint32_t width,uint32_t height) {
    @autoreleasepool {
        NSDictionary *params = @{(__bridge id)kIOSurfaceWidth:@(width),
                                 (__bridge id)kIOSurfaceHeight:@(height),
                                 (__bridge id)kIOSurfaceBytesPerElement:@4,
                                 (__bridge id)kIOSurfacePixelFormat:@((uint32_t)'BGRA')};
        return IOSurfaceCreate((__bridge CFDictionaryRef)params);
    }
}

void gui_release_image(IOSurfaceRef image) { CFRelease(image); }

// The only allowed launch target is the owner's saved installation path.
// Check on disk before exec and check the actual child again on the stream.
bool gui_verify_executable(const char *path) {
    @autoreleasepool {
        NSString *executable = [NSFileManager.defaultManager
            stringWithFileSystemRepresentation:path length:strlen(path)];
        if (!executable.isAbsolutePath) return false;
        NSURL *url = [NSURL fileURLWithPath:executable isDirectory:NO];
        SecCodeRef owner = NULL;
        SecRequirementRef requirement = NULL;
        SecStaticCodeRef target = NULL;
        bool valid = SecCodeCopySelf(kSecCSDefaultFlags, &owner) == errSecSuccess &&
            SecCodeCopyDesignatedRequirement(owner, kSecCSDefaultFlags, &requirement) == errSecSuccess &&
            SecStaticCodeCreateWithPath((__bridge CFURLRef)url, kSecCSDefaultFlags, &target) == errSecSuccess &&
            SecStaticCodeCheckValidity(target, kSecCSStrictValidate, requirement) == errSecSuccess;
        if (requirement) CFRelease(requirement);
        if (owner) CFRelease(owner);
        if (target) CFRelease(target);
        return valid;
    }
}

bool gui_verify_worker(pid_t pid) {
    @autoreleasepool {
        SecCodeRef owner = NULL;
        SecCodeRef worker = NULL;
        SecRequirementRef requirement = NULL;
        NSDictionary *attributes = @{(__bridge id)kSecGuestAttributePid:@(pid)};
        bool valid = SecCodeCopySelf(kSecCSDefaultFlags, &owner) == errSecSuccess &&
            SecCodeCopyDesignatedRequirement(owner, kSecCSDefaultFlags, &requirement) == errSecSuccess &&
            SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attributes, kSecCSDefaultFlags, &worker) == errSecSuccess &&
            SecCodeCheckValidity(worker, kSecCSStrictValidate, requirement) == errSecSuccess;
        if (requirement) CFRelease(requirement);
        if (owner) CFRelease(owner);
        if (worker) CFRelease(worker);
        return valid;
    }
}

// The texture belongs to the selected wgpu Metal device. The worker retains
// the IOSurface until its command buffer reports completion.
void *gui_surface_texture(void *raw_device, IOSurfaceRef surface, bool srgb) {
    @autoreleasepool {
        id<MTLDevice> gpu = (__bridge id<MTLDevice>)raw_device;
        MTLPixelFormat format = srgb ? MTLPixelFormatBGRA8Unorm_sRGB : MTLPixelFormatBGRA8Unorm;
        MTLTextureDescriptor *desc = [MTLTextureDescriptor
            texture2DDescriptorWithPixelFormat:format
            width:IOSurfaceGetWidth(surface) height:IOSurfaceGetHeight(surface) mipmapped:NO];
        desc.storageMode = MTLStorageModeShared;
        desc.usage = MTLTextureUsageRenderTarget;
        id<MTLTexture> texture = [gpu newTextureWithDescriptor:desc iosurface:surface plane:0];
        return (__bridge_retained void *)texture;
    }
}

bool gui_sample_image(IOSurfaceRef image, uint8_t bgra[4]) {
    if (IOSurfaceLock(image,kIOSurfaceLockReadOnly,NULL)) return false;
    const uint8_t *p = IOSurfaceGetBaseAddress(image);
    memcpy(bgra, p + (IOSurfaceGetHeight(image)/2) * IOSurfaceGetBytesPerRow(image)
                   + (IOSurfaceGetWidth(image)/2) * 4, 4);
    return !IOSurfaceUnlock(image,kIOSurfaceLockReadOnly,NULL);
}

size_t gui_image_difference(IOSurfaceRef a, IOSurfaceRef b) {
    size_t w = IOSurfaceGetWidth(a);
    size_t h = IOSurfaceGetHeight(a);
    if (w != IOSurfaceGetWidth(b) || h != IOSurfaceGetHeight(b)) return SIZE_MAX;
    if (IOSurfaceLock(a,kIOSurfaceLockReadOnly,NULL)) return SIZE_MAX;
    if (IOSurfaceLock(b,kIOSurfaceLockReadOnly,NULL)) {
        IOSurfaceUnlock(a,kIOSurfaceLockReadOnly,NULL);
        return SIZE_MAX;
    }
    size_t count = 0;
    for (size_t y = 0; y < h; ++y) {
        const uint32_t *left = (const uint32_t *)((uint8_t *)IOSurfaceGetBaseAddress(a)
                                               + y * IOSurfaceGetBytesPerRow(a));
        const uint32_t *right = (const uint32_t *)((uint8_t *)IOSurfaceGetBaseAddress(b)
                                                + y * IOSurfaceGetBytesPerRow(b));
        for (size_t x = 0; x < w; ++x) if (left[x] != right[x]) ++count;
    }
    IOSurfaceUnlock(b,kIOSurfaceLockReadOnly,NULL);
    IOSurfaceUnlock(a,kIOSurfaceLockReadOnly,NULL);
    return count;
}

#import <AppKit/AppKit.h>

// Keep the NSView on the main thread. The host's IO thread uses the retained
// layer and queue to copy the renderer's shared IOSurface into a drawable.
@interface WindowPresentation : NSObject
@property(nonatomic, strong) CAMetalLayer *layer;
@property(nonatomic, strong) id<MTLCommandQueue> queue;
@end
@implementation WindowPresentation
@end

void *gui_prepare_layer(void *raw_view) {
    @autoreleasepool {
        if (!NSThread.isMainThread) return NULL;
        NSView *view = (__bridge NSView *)raw_view;
        if (![view.layer isKindOfClass:CAMetalLayer.class]) return NULL;
        CAMetalLayer *layer = (CAMetalLayer *)view.layer;
        if (!layer.device) return NULL;
        WindowPresentation *p = [WindowPresentation new];
        p.layer = layer;
        p.queue = [layer.device newCommandQueue];
        if (!p.queue) return NULL;
        layer.framebufferOnly = NO;
        return (__bridge_retained void *)p;
    }
}

void gui_drop_ref(void *raw) { CFRelease(raw); }

bool gui_layer_matches(void *raw_view, void *raw_layer) {
    if (!NSThread.isMainThread) return false;
    NSView *view = (__bridge NSView *)raw_view;
    WindowPresentation *p = (__bridge WindowPresentation *)raw_layer;
    return view.layer == p.layer && p.layer.device == p.queue.device && !p.layer.framebufferOnly;
}

typedef struct {
    uintptr_t window, responder, display, number;
    double x, y, scale;
    bool key, onScreen, miniaturized;
} ViewProperties;

// These references never leave this process or get dereferenced later.
bool gui_view_properties(void *raw_view, ViewProperties *out) {
    if (!NSThread.isMainThread) return false;
    NSView *view = (__bridge NSView *)raw_view;
    NSWindow *window = view.window;
    if (!window || !window.screen) return false;
    *out = (ViewProperties){
        (uintptr_t)(__bridge void *)window,
        (uintptr_t)(__bridge void *)window.firstResponder,
        [window.screen.deviceDescription[@"NSScreenNumber"] unsignedIntegerValue],
        window.windowNumber, window.frame.origin.x, window.frame.origin.y,
        window.backingScaleFactor, window.keyWindow,
        (window.occlusionState & NSWindowOcclusionStateVisible) != 0, window.miniaturized
    };
    return true;
}

void gui_use_embedded_renderer(void *raw_view) {
    NSView *view = (__bridge NSView *)raw_view;
    if (NSThread.isMainThread && [view.layer isKindOfClass:CAMetalLayer.class]) {
        ((CAMetalLayer *)view.layer).presentsWithTransaction = NO;
    }
}

void *gui_prepare_image(void *raw_layer, IOSurfaceRef image, uint64_t *gpu_nanos) {
    @autoreleasepool {
        WindowPresentation *p = (__bridge WindowPresentation *)raw_layer;
        CAMetalLayer *layer = p.layer;
        const NSUInteger width = IOSurfaceGetWidth(image);
        const NSUInteger height = IOSurfaceGetHeight(image);
        if (layer.drawableSize.width != width || layer.drawableSize.height != height ||
            layer.framebufferOnly || p.queue.device != layer.device) return NULL;
        id<CAMetalDrawable> drawable = [layer nextDrawable];
        if (!drawable || drawable.texture.width != width || drawable.texture.height != height)
            return NULL;
        MTLPixelFormat format = drawable.texture.pixelFormat;
        if (format != MTLPixelFormatBGRA8Unorm_sRGB && format != MTLPixelFormatBGRA8Unorm)
            return NULL;
        MTLTextureDescriptor *td = [MTLTextureDescriptor
            texture2DDescriptorWithPixelFormat:format width:width height:height mipmapped:NO];
        td.storageMode = MTLStorageModeShared;
        td.usage = MTLTextureUsageShaderRead;
        id<MTLTexture> texture = [p.queue.device newTextureWithDescriptor:td iosurface:image plane:0];
        if (!texture) return NULL;
        id<MTLCommandBuffer> cmd = [p.queue commandBuffer];
        id<MTLBlitCommandEncoder> encoder = [cmd blitCommandEncoder];
        if (!encoder) return NULL;
        [encoder copyFromTexture:texture toTexture:drawable.texture];
        [encoder endEncoding];
        [cmd commit];
        [cmd waitUntilCompleted];
        if (cmd.status != MTLCommandBufferStatusCompleted) return NULL;
        // Zero means the device did not provide GPU timestamps.
        if (gpu_nanos && cmd.GPUStartTime > 0 && cmd.GPUEndTime > cmd.GPUStartTime)
            *gpu_nanos = (uint64_t)((cmd.GPUEndTime - cmd.GPUStartTime) * 1e9);
        return (__bridge_retained void *)drawable;
    }
}

bool gui_present_images(void * const *views, void * const *raw_frames, size_t count,
        uint64_t generation, void (*complete)(uint64_t)) {
    @autoreleasepool {
        if (!NSThread.isMainThread || !count) return false;
        // Reject the whole set before touching any layer.
        for (size_t i = 0; i < count; i++) {
            NSView *view = (__bridge NSView *)views[i];
            id<CAMetalDrawable> d = (__bridge id<CAMetalDrawable>)raw_frames[i];
            if (!d && view.window &&
                !(view.window.occlusionState & NSWindowOcclusionStateVisible)) continue;
            if (!d || !view.window || view.layer != d.layer ||
                d.layer.drawableSize.width != d.texture.width ||
                d.layer.drawableSize.height != d.texture.height) return false;
        }
        // An ordinary single-view repaint needs no group completion.
        if (generation == 0 && count == 1) {
            id<CAMetalDrawable> d = (__bridge id<CAMetalDrawable>)raw_frames[0];
            if (d) {
                d.layer.presentsWithTransaction = NO;
                [d present];
            }
            return true;
        }
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        if (generation) {
            [CATransaction setCompletionBlock:^{ complete(generation); }];
        }
        for (size_t i = 0; i < count; i++) {
            id<CAMetalDrawable> d = (__bridge id<CAMetalDrawable>)raw_frames[i];
            if (!d) continue;
            d.layer.presentsWithTransaction = YES;
            [d present];
        }
        [CATransaction commit];
        return true;
    }
}
