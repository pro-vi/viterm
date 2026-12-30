// Window-server observations only, inside the checks VM. Don't capture a
// desktop, audio, another application, or a window inferred from its title.
#import <Cocoa/Cocoa.h>
#import <AVFoundation/AVFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <libproc.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <sys/resource.h>
#include <signal.h>

static void emit(NSDictionary *values) {
    NSData *data = [NSJSONSerialization dataWithJSONObject:values options:0 error:nil];
    if (!data) exit(6);
    flockfile(stdout);
    fwrite(data.bytes,1,data.length,stdout);
    fputc('\n',stdout);
    fflush(stdout);
    funlockfile(stdout);
}

static BOOL fixture(pid_t pid,const char *path) {
    char exe[PROC_PIDPATHINFO_MAXSIZE], checked[PATH_MAX];
    return pid>1 && realpath(path,checked) && proc_pidpath(pid,exe,sizeof(exe))>0
        && !strcmp(exe,checked) && strstr(exe,"/window-engine-") && strstr(exe,"/Contents/MacOS/wezterm-gui");
}

static int usage(pid_t pid) {
    struct rusage_info_v4 data;
    if (proc_pid_rusage(pid,RUSAGE_INFO_V4,(rusage_info_t *)&data)!=0) return 7;
    mach_timebase_info_data_t scale;
    mach_timebase_info(&scale);
    double ns = scale.numer/(double)scale.denom;
    // Only a task name can be obtained here. A guest can expose no GPU
    // counter at all. Preserve that distinction from a change of zero.
    mach_port_name_t task = MACH_PORT_NULL;
    id gpu = NSNull.null;
    if (task_name_for_pid(mach_task_self(),pid,&task)==KERN_SUCCESS) {
        task_power_info_v2_data_t power = {0};
        mach_msg_type_number_t size = TASK_POWER_INFO_V2_COUNT;
        if (task_info(task,TASK_POWER_INFO_V2,(task_info_t)&power,&size)==KERN_SUCCESS) {
            gpu = @(power.gpu_energy.task_gpu_utilisation);
        }
        mach_port_deallocate(mach_task_self(),task);
    }
    emit(@{@"pid":@(pid),@"mach":@(mach_absolute_time()),@"ns_per_tick":@(ns),
           @"start":@(data.ri_proc_start_abstime),@"rss":@(data.ri_resident_size),
           @"footprint":@(data.ri_phys_footprint),@"high":@(data.ri_lifetime_max_phys_footprint),
           @"user":@(data.ri_user_time),@"system":@(data.ri_system_time),
           @"interrupts":@(data.ri_interrupt_wkups),@"idle":@(data.ri_pkg_idle_wkups),@"gpu":gpu});
    return 0;
}

static BOOL front(pid_t pid,CGWindowID number) {
    if (NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier!=pid) return NO;
    NSArray *list = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly|kCGWindowListExcludeDesktopElements,kCGNullWindowID));
    for (NSDictionary *window in list) {
        if ([window[@"kCGWindowLayer"] intValue]!=0) continue;
        return [window[@"kCGWindowOwnerPID"] intValue]==pid &&
               [window[@"kCGWindowNumber"] unsignedIntValue]==number;
    }
    return NO;
}

static int wheel(pid_t pid,CGWindowID number,int count,int gap) {
    if (count<=0 || count>250 || gap<1 || gap>1000 || !front(pid,number)) return 4;
    for (int i=0;i<count;i++) {
        if (!front(pid,number)) return 4;
        CGEventRef event=CGEventCreateScrollWheelEvent(NULL,kCGScrollEventUnitLine,1,1);
        if (!event) return 5;
        CGEventSetFlags(event,0);
        CGEventPost(kCGHIDEventTap,event);
        CFRelease(event);
        usleep(gap*1000);
    }
    return 0;
}

// A row is blue, twelve opposite red-green pairs, blue. Each cell of the
// code spans two character columns. A transition within the row, a blank
// image, text or a cursor flash must not register as the next echoed code.
static int decode(CVPixelBufferRef buffer,int cols,int rows) {
    if (CVPixelBufferGetPixelFormatType(buffer)!=kCVPixelFormatType_32BGRA) return -3;
    if (CVPixelBufferLockBaseAddress(buffer,kCVPixelBufferLock_ReadOnly)!=kCVReturnSuccess) return -4;
    const size_t w = CVPixelBufferGetWidth(buffer),h=CVPixelBufferGetHeight(buffer);
    uint8_t *base = CVPixelBufferGetBaseAddress(buffer);
    const uint8_t *row = base+(h/(2*rows))*CVPixelBufferGetBytesPerRow(buffer);
    int value=0,last=-1;
    for (int i=0;i<26;i++) {
        size_t pos = (2*i+1)*w/cols;
        const uint8_t *pixel = row+4*pos;
        int b=pixel[0],g=pixel[1],r=pixel[2];
        if (i==0 || i==25) {
            if (b<80 || b<=r+40 || b<=g+40) {value=-1;break;}
        } else {
            int bit = r>g+40 && r>b+40 ? 0 : (g>r+40 && g>b+40 ? 1 : -1);
            if (bit<0 || (i%2==0 && bit==last)) {value=-2;break;}
            if (i%2) {value=value*2+bit;last=bit;}
        }
    }
    CVPixelBufferUnlockBaseAddress(buffer,kCVPixelBufferLock_ReadOnly);
    return value;
}

@interface Observer : NSObject<SCStreamOutput,SCStreamDelegate,SCRecordingOutputDelegate>
@property(nonatomic,strong) NSURL *movie;
@property(nonatomic,strong) SCRecordingOutput *recording;
@property(nonatomic,strong) SCStream *stream;
@property int cols,rows;
@property(nonatomic,strong) NSMutableData *previous;
@end

@implementation Observer
- (void)recordingOutputDidStartRecording:(SCRecordingOutput *)recordingOutput {
    emit(@{@"recording":@(mach_absolute_time())});
}
- (void)recordingOutputDidFinishRecording:(SCRecordingOutput *)recordingOutput {
    emit(@{@"finished":@(mach_absolute_time())});
    exit(0);
}
- (void)recordingOutput:(SCRecordingOutput *)recordingOutput didFailWithError:(NSError *)error {
    emit(@{@"error":@"recording",@"code":@(error.code)});
    exit(17);
}
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    emit(@{@"error":@"stream stopped",@"code":@(error.code)});
    exit(15);
}
- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
       ofType:(SCStreamOutputType)type {
    @autoreleasepool {
        uint64_t seen = mach_absolute_time();
        NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample,NO);
        NSDictionary *metadata = attachments.firstObject;
        NSNumber *status=metadata[SCStreamFrameInfoStatus];
        if (!status || type!=SCStreamOutputTypeScreen) return;
        if (status.integerValue==SCFrameStatusIdle) return;
        CVPixelBufferRef frame=CMSampleBufferGetImageBuffer(sample);
        NSNumber *display=metadata[SCStreamFrameInfoDisplayTime];
        if (self.previous) {
            if (status.integerValue != SCFrameStatusComplete || !display || !frame) return;
            if (CVPixelBufferLockBaseAddress(frame,kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) exit(19);
            size_t stride = CVPixelBufferGetBytesPerRow(frame);
            size_t bytes = 4 * CVPixelBufferGetWidth(frame);
            size_t height = CVPixelBufferGetHeight(frame);
            uint8_t *source = CVPixelBufferGetBaseAddress(frame);
            if (!source || bytes > stride || !bytes || !height) exit(20);
            BOOL first = self.previous.length == 0;
            if (first) self.previous.length = bytes * height;
            if (self.previous.length != bytes * height) exit(21);
            uint8_t *prior = self.previous.mutableBytes;
            NSMutableArray *spans = [NSMutableArray array];
            for (size_t y=0; y<height; ++y) {
                if (!first && memcmp(prior,source,bytes)) {
                    // Report the exact changed pixels as half-open BGRA runs.
                    size_t x = 0;
                    while (x < bytes) {
                        if (!memcmp(prior+x,source+x,4)) {
                            x += 4;
                            continue;
                        }
                        size_t begin = x;
                        do { x += 4; } while (x < bytes && memcmp(prior+x,source+x,4));
                        [spans addObject:@[@(y), @(begin / 4), @(x / 4)]];
                    }
                }
                memcpy(prior,source,bytes);
                prior += bytes;
                source += stride;
            }
            CVPixelBufferUnlockBaseAddress(frame,kCVPixelBufferLock_ReadOnly);
            emit(@{@"display":display,@"initial":@(first),@"spans":spans});
            return;
        }
        emit(@{@"status":status,@"display":display ?: @0,@"seen":@(seen),
               @"value":@(frame?decode(frame,self.cols,self.rows):-5)});
    }
}
- (void)start:(pid_t)pid number:(CGWindowID)number {
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
        completionHandler:^(SCShareableContent *content,NSError *error) {
        SCWindow *target=nil;
        for (SCWindow *window in content.windows) {
            if (window.windowID==number && window.owningApplication.processID==pid) {target=window;break;}
        }
        if (!target) {emit(@{@"error":@"no fixture window",@"code":@(error.code)});exit(9);}
        SCContentFilter *filter=[[SCContentFilter alloc] initWithDesktopIndependentWindow:target];
        SCStreamConfiguration *cfg=[SCStreamConfiguration new];
        cfg.width=round(target.frame.size.width*filter.pointPixelScale);
        cfg.height=round(target.frame.size.height*filter.pointPixelScale);
        cfg.ignoreShadowsSingleWindow=YES;
        cfg.showsCursor=(self.movie!=nil);
        cfg.capturesAudio=NO;
        cfg.queueDepth=3;
        cfg.minimumFrameInterval=CMTimeMake(1,self.movie ? 60 : 120);
        cfg.pixelFormat=kCVPixelFormatType_32BGRA;
        self.stream=[[SCStream alloc] initWithFilter:filter configuration:cfg delegate:self];
        NSError *why=nil;
        dispatch_queue_t q=dispatch_queue_create("synthetic-output",DISPATCH_QUEUE_SERIAL);
        if (self.movie) {
            SCRecordingOutputConfiguration *record=[SCRecordingOutputConfiguration new];
            record.outputURL=self.movie;
            record.outputFileType=AVFileTypeMPEG4;
            record.videoCodecType=AVVideoCodecTypeH264;
            self.recording=[[SCRecordingOutput alloc] initWithConfiguration:record delegate:self];
            if (![self.stream addRecordingOutput:self.recording error:&why]) {
                emit(@{@"error":@"recording output",@"code":@(why.code)});exit(16);
            }
        } else if (![self.stream addStreamOutput:self type:SCStreamOutputTypeScreen
                       sampleHandlerQueue:q error:&why]) {
            emit(@{@"error":@"stream output",@"code":@(why.code)});exit(10);
        }
        [self.stream startCaptureWithCompletionHandler:^(NSError *error) {
            if (error) {emit(@{@"error":@"capture",@"code":@(error.code)});exit(11);}
            mach_timebase_info_data_t scale;
            mach_timebase_info(&scale);
            emit(@{@"width":@(cfg.width),@"height":@(cfg.height),@"ns_per_tick":@(scale.numer/(double)scale.denom)});
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY,0),^{
                (void)getchar();
                [self.stream stopCaptureWithCompletionHandler:^(NSError *err) {
                    if (err || !self.recording) exit(err ? 12 : 0);
                }];
            });
        }];
    }];
}
@end

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc<4 || !getenv("CHECKS_VM") || strcmp(getenv("CHECKS_VM"),"1")) return 2;
        pid_t pid=atoi(argv[2]);
        if (!fixture(pid,argv[3])) return 3;
        if (argc==4 && !strcmp(argv[1],"usage")) return usage(pid);
        if (argc!=7 && argc!=6 && argc!=5) return 2;
        CGWindowID number=(CGWindowID)strtoul(argv[4],NULL,10);
        if (argc==7 && !strcmp(argv[1],"scroll")) return wheel(pid,number,atoi(argv[5]),atoi(argv[6]));
        if (!front(pid,number) || !CGPreflightScreenCaptureAccess()) return 13;
        Observer *watch=[Observer new];
        if (argc==6 && !strcmp(argv[1],"record")) {
            NSString *name=@(argv[5]);
            if (![name.lastPathComponent isEqualToString:name] || ![name.pathExtension isEqualToString:@"mp4"] ||
                    [NSFileManager.defaultManager fileExistsAtPath:name]) return 18;
            watch.movie=[NSURL fileURLWithPath:name];
        } else if (argc==5 && !strcmp(argv[1],"motion")) {
            watch.previous = [NSMutableData data];
        } else if (argc==7 && !strcmp(argv[1],"watch")) {
            watch.cols=atoi(argv[5]);watch.rows=atoi(argv[6]);
            if (watch.cols<52 || watch.rows<1) return 14;
        } else return 2;
        [watch start:pid number:number];
        [[NSRunLoop currentRunLoop] run];
    }
    return 1;
}
