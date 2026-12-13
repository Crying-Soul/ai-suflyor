#import <CoreAudio/AudioHardwareTapping.h>
#import <CoreAudio/CATapDescription.h>
#import <CoreAudio/CoreAudio.h>
#import <Foundation/Foundation.h>

typedef void (*SuflyorLoopbackCallback)(const float *const *buffers, uint32_t buffer_count, uint32_t frames,
                                        uint32_t channels_per_buffer, double sample_rate, void *context);

typedef struct {
    AudioObjectID tap_id;
    AudioObjectID aggregate_id;
    AudioDeviceIOProcID io_proc;
    SuflyorLoopbackCallback callback;
    void *callback_context;
    AudioStreamBasicDescription format;
} SuflyorLoopback;

static void write_error(char *buffer, size_t buffer_length, NSString *message, OSStatus status) {
    if (buffer == NULL || buffer_length == 0) {
        return;
    }
    snprintf(buffer, buffer_length, "%s (CoreAudio status %d)", message.UTF8String, (int)status);
}

static OSStatus loopback_io_proc(AudioObjectID device, const AudioTimeStamp *now, const AudioBufferList *input_data,
                                 const AudioTimeStamp *input_time, AudioBufferList *output_data,
                                 const AudioTimeStamp *output_time, void *client_data) {
    (void)device;
    (void)now;
    (void)input_time;
    (void)output_data;
    (void)output_time;

    SuflyorLoopback *loopback = client_data;
    if (loopback == NULL || loopback->callback == NULL || input_data == NULL) {
        return noErr;
    }

    if (input_data->mNumberBuffers == 0) {
        return noErr;
    }
    uint32_t frames = 0;
    uint32_t channels_per_buffer = 0;
    const float *buffers[input_data->mNumberBuffers];
    for (uint32_t index = 0; index < input_data->mNumberBuffers; index++) {
        const AudioBuffer buffer = input_data->mBuffers[index];
        if (buffer.mData == NULL || buffer.mNumberChannels == 0) {
            return noErr;
        }
        uint32_t buffer_frames = buffer.mDataByteSize / loopback->format.mBytesPerFrame;
        if (index == 0) {
            frames = buffer_frames;
            channels_per_buffer = buffer.mNumberChannels;
        } else if (frames != buffer_frames || channels_per_buffer != buffer.mNumberChannels) {
            return noErr;
        }
        buffers[index] = buffer.mData;
    }

    if (frames > 0) {
        loopback->callback(buffers, input_data->mNumberBuffers, frames, channels_per_buffer,
                           loopback->format.mSampleRate, loopback->callback_context);
    }
    return noErr;
}

int suflyor_loopback_create(SuflyorLoopback **out_loopback, double *out_sample_rate, uint32_t *out_channels,
                            char *error_buffer, size_t error_buffer_length) {
    if (@available(macOS 14.2, *)) {
        @autoreleasepool {
            SuflyorLoopback *loopback = calloc(1, sizeof(SuflyorLoopback));
            if (loopback == NULL) {
                write_error(error_buffer, error_buffer_length, @"Could not allocate loopback state", memFullErr);
                return -1;
            }

            CATapDescription *description = [[CATapDescription alloc] initStereoGlobalTapButExcludeProcesses:@[]];
            description.name = @"Suflyor system audio";
            description.privateTap = YES;
            description.muteBehavior = CATapUnmuted;

            OSStatus status = AudioHardwareCreateProcessTap(description, &loopback->tap_id);
            if (status != noErr) {
                write_error(error_buffer, error_buffer_length, @"Could not create system audio process tap", status);
                free(loopback);
                return status;
            }

            NSString *uid = [NSString stringWithFormat:@"ai-suflyor-loopback-%@", NSUUID.UUID.UUIDString];
            NSDictionary *tap = @{@kAudioSubTapUIDKey : description.UUID.UUIDString};
            NSDictionary *aggregate = @{
                @kAudioAggregateDeviceNameKey : @"Suflyor System Audio",
                @kAudioAggregateDeviceUIDKey : uid,
                @kAudioAggregateDeviceTapListKey : @[ tap ],
                @kAudioAggregateDeviceIsPrivateKey : @YES,
                @kAudioAggregateDeviceTapAutoStartKey : @YES,
            };
            status = AudioHardwareCreateAggregateDevice((__bridge CFDictionaryRef)aggregate, &loopback->aggregate_id);
            if (status != noErr) {
                write_error(error_buffer, error_buffer_length, @"Could not create private aggregate audio device",
                            status);
                AudioHardwareDestroyProcessTap(loopback->tap_id);
                free(loopback);
                return status;
            }

            AudioObjectPropertyAddress address = {
                .mSelector = kAudioDevicePropertyStreamFormat,
                .mScope = kAudioDevicePropertyScopeInput,
                .mElement = kAudioObjectPropertyElementMain,
            };
            UInt32 size = sizeof(loopback->format);
            status = AudioObjectGetPropertyData(loopback->aggregate_id, &address, 0, NULL, &size, &loopback->format);
            if (status != noErr || loopback->format.mFormatID != kAudioFormatLinearPCM ||
                (loopback->format.mFormatFlags & kAudioFormatFlagIsFloat) == 0 ||
                loopback->format.mBitsPerChannel != 32 || loopback->format.mBytesPerFrame == 0) {
                write_error(error_buffer, error_buffer_length, @"The system audio tap did not provide 32-bit float PCM",
                            status);
                AudioHardwareDestroyAggregateDevice(loopback->aggregate_id);
                AudioHardwareDestroyProcessTap(loopback->tap_id);
                free(loopback);
                return status == noErr ? -1 : status;
            }

            *out_sample_rate = loopback->format.mSampleRate;
            *out_channels = loopback->format.mChannelsPerFrame;
            *out_loopback = loopback;
            return noErr;
        }
    }
    write_error(error_buffer, error_buffer_length, @"System audio capture requires macOS 14.2 or later", -1);
    return -1;
}

int suflyor_loopback_start(SuflyorLoopback *loopback, SuflyorLoopbackCallback callback, void *context,
                           char *error_buffer, size_t error_buffer_length) {
    if (loopback == NULL) {
        write_error(error_buffer, error_buffer_length, @"Loopback state is missing", -1);
        return -1;
    }
    loopback->callback = callback;
    loopback->callback_context = context;
    OSStatus status = AudioDeviceCreateIOProcID(loopback->aggregate_id, loopback_io_proc, loopback, &loopback->io_proc);
    if (status == noErr) {
        status = AudioDeviceStart(loopback->aggregate_id, loopback->io_proc);
    }
    if (status != noErr) {
        write_error(error_buffer, error_buffer_length, @"Could not start system audio capture", status);
        if (loopback->io_proc != NULL) {
            AudioDeviceDestroyIOProcID(loopback->aggregate_id, loopback->io_proc);
            loopback->io_proc = NULL;
        }
    }
    return status;
}

void suflyor_loopback_destroy(SuflyorLoopback *loopback) {
    if (loopback == NULL) {
        return;
    }
    if (loopback->io_proc != NULL) {
        AudioDeviceStop(loopback->aggregate_id, loopback->io_proc);
        AudioDeviceDestroyIOProcID(loopback->aggregate_id, loopback->io_proc);
    }
    if (loopback->aggregate_id != kAudioObjectUnknown) {
        AudioHardwareDestroyAggregateDevice(loopback->aggregate_id);
    }
    if (loopback->tap_id != kAudioObjectUnknown) {
        AudioHardwareDestroyProcessTap(loopback->tap_id);
    }
    free(loopback);
}
