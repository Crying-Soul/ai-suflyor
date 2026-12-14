#import <Cocoa/Cocoa.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <unistd.h>

static void copy_text(char *buffer, size_t length, NSString *text) {
    if (buffer && length) {
        snprintf(buffer, length, "%s", text.UTF8String ?: "");
    }
}

static BOOL is_assistant(SCRunningApplication *app) {
    return app.processID == getpid() || app.processID == getppid() ||
           [app.bundleIdentifier isEqualToString:@"local.suflyor"];
}

// CoreGraphics supplies the actual front-to-back order; SCShareableContent's
// window list alone does not identify which of an application's windows is active.
static SCWindow *frontmost_window(SCShareableContent *content, pid_t pid) {
    NSArray *ordered = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    for (NSDictionary *info in ordered) {
        if ([info[(id)kCGWindowOwnerPID] intValue] != pid || [info[(id)kCGWindowLayer] intValue] != 0) {
            continue;
        }
        CGWindowID window_id = [info[(id)kCGWindowNumber] unsignedIntValue];
        for (SCWindow *window in content.windows) {
            if (window.windowID == window_id && window.isOnScreen && !is_assistant(window.owningApplication)) {
                return window;
            }
        }
    }
    return nil;
}

// mode 0: frontmost window; 1: display under the cursor; 2: explicit display
// rectangle in logical screen points. Display capture excludes our application.
int suflyor_capture_screen(int mode, double x, double y, double w, double h, uint8_t **out_pixels, uint32_t *out_width,
                           uint32_t *out_height, char *source, size_t source_size, char *error, size_t error_size) {
    *out_pixels = NULL;
    if (@available(macOS 14.0, *)) {
        @autoreleasepool {
            dispatch_semaphore_t listed = dispatch_semaphore_create(0);
            __block SCShareableContent *content = nil;
            __block NSError *list_error = nil;
            [SCShareableContent getShareableContentExcludingDesktopWindows:YES
                                                       onScreenWindowsOnly:YES
                                                         completionHandler:^(SCShareableContent *value, NSError *err) {
                                                           content = value;
                                                           list_error = err;
                                                           dispatch_semaphore_signal(listed);
                                                         }];
            if (dispatch_semaphore_wait(listed, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)) != 0) {
                copy_text(error, error_size, @"Screen Recording permission request timed out");
                return -1;
            }
            if (!content) {
                copy_text(error, error_size,
                          list_error.localizedDescription
                              ?: @"Screen Recording permission is unavailable or the request timed out");
                return -1;
            }

            SCContentFilter *filter = nil;
            SCStreamConfiguration *config = [SCStreamConfiguration new];
            NSString *label = nil;
            CGSize size;
            if (mode == 0) {
                pid_t pid = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
                SCWindow *target = frontmost_window(content, pid);
                if (!target) {
                    copy_text(error, error_size, @"Select a work window outside Suflyor and try again");
                    return -1;
                }
                filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:target];
                size = filter.contentRect.size;
                label = target.title.length ? target.title : target.owningApplication.applicationName;
                config.ignoreShadowsSingleWindow = YES;
            } else {
                CGRect rect = CGRectMake(x, y, w, h);
                CGEventRef event = CGEventCreate(NULL);
                CGPoint cursor = event ? CGEventGetLocation(event) : CGPointZero;
                if (event)
                    CFRelease(event);
                SCDisplay *target = nil;
                for (SCDisplay *display in content.displays) {
                    if (mode == 2 ? CGRectContainsRect(display.frame, rect)
                                  : CGRectContainsPoint(display.frame, cursor)) {
                        target = display;
                        break;
                    }
                }
                if (!target) {
                    copy_text(error, error_size, @"The requested area must fit inside one available display");
                    return -1;
                }
                NSMutableArray<SCRunningApplication *> *excluded = [NSMutableArray array];
                for (SCRunningApplication *app in content.applications) {
                    if (is_assistant(app))
                        [excluded addObject:app];
                }
                filter = [[SCContentFilter alloc] initWithDisplay:target
                                            excludingApplications:excluded
                                                 exceptingWindows:@[]];
                size = mode == 2 ? rect.size : target.frame.size;
                if (mode == 2) {
                    config.sourceRect = CGRectOffset(rect, -target.frame.origin.x, -target.frame.origin.y);
                }
                label = @"display (Suflyor excluded)";
            }
            if (size.width < 1 || size.height < 1) {
                copy_text(error, error_size, @"The selected window has an empty frame");
                return -1;
            }
            // Bound the intermediate bitmap; the shared encoder makes the final
            // 1568-pixel image and thumbnail on both platforms.
            double scale = MIN(filter.pointPixelScale, 4096.0 / MAX(size.width, size.height));
            config.width = MAX(1, lround(size.width * scale));
            config.height = MAX(1, lround(size.height * scale));
            config.showsCursor = NO;
            config.capturesAudio = NO;

            dispatch_semaphore_t captured = dispatch_semaphore_create(0);
            __block NSData *pixels = nil;
            __block NSString *capture_error = nil;
            __block uint32_t width = 0;
            __block uint32_t height = 0;
            [SCScreenshotManager
                captureImageWithFilter:filter
                         configuration:config
                     completionHandler:^(CGImageRef image, NSError *err) {
                       if (!image) {
                           capture_error = err.localizedDescription ?: @"ScreenCaptureKit returned an empty image";
                       } else {
                           width = (uint32_t)CGImageGetWidth(image);
                           height = (uint32_t)CGImageGetHeight(image);
                           if (width == 0 || height == 0 || width > 8192 || height > 8192) {
                               capture_error = @"ScreenCaptureKit returned invalid image dimensions";
                           } else {
                               NSMutableData *data = [NSMutableData dataWithLength:(size_t)width * height * 4];
                               CGColorSpaceRef colors = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
                               CGContextRef context =
                                   CGBitmapContextCreate(data.mutableBytes, width, height, 8, (size_t)width * 4, colors,
                                                         kCGBitmapByteOrder32Big | kCGImageAlphaPremultipliedLast);
                               CGColorSpaceRelease(colors);
                               if (context) {
                                   CGContextSetRGBFillColor(context, 1, 1, 1, 1);
                                   CGContextFillRect(context, CGRectMake(0, 0, width, height));
                                   CGContextDrawImage(context, CGRectMake(0, 0, width, height), image);
                                   CGContextRelease(context);
                                   pixels = data;
                               } else {
                                   capture_error = @"Could not allocate the screenshot bitmap";
                               }
                           }
                       }
                       dispatch_semaphore_signal(captured);
                     }];
            // The completion captures only ARC-managed state. A late completion
            // after timeout cannot write to the caller's stack or output buffer.
            if (dispatch_semaphore_wait(captured, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)) != 0) {
                copy_text(error, error_size, @"The screenshot request timed out");
                return -1;
            }
            if (!pixels) {
                copy_text(error, error_size, capture_error ?: @"The screenshot request timed out");
                return -1;
            }
            uint8_t *copy = malloc(pixels.length);
            if (!copy) {
                copy_text(error, error_size, @"Could not allocate screenshot output");
                return -1;
            }
            memcpy(copy, pixels.bytes, pixels.length);
            *out_pixels = copy;
            *out_width = width;
            *out_height = height;
            copy_text(source, source_size, label);
            return 0;
        }
    }
    copy_text(error, error_size, @"Screen capture requires macOS 14 or newer");
    return -1;
}

void suflyor_free_screen(uint8_t *pixels) {
    free(pixels);
}
