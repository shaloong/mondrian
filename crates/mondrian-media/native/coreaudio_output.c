// A named layout must be validated on the very AUHAL that renders it.
// The normal mono, stereo and discrete paths remain with CPAL.
#include <AudioToolbox/AudioToolbox.h>
#include <CoreAudio/CoreAudio.h>
#include <Block.h>
#include <dispatch/dispatch.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

enum { MaxChannels = 64 };
typedef struct {
    AudioUnit unit;
    AudioDeviceID device;
    double rate;
    UInt32 channels;
    UInt32 latency;
    void *context;
    void (*render)(void *, float *, UInt32, UInt64, UInt32);
    void (*failed)(void *);
    dispatch_queue_t notifications;
    AudioObjectPropertyListenerBlock listener;
    dispatch_block_t detach;
    unsigned watched;
    atomic_bool invalidated;
    bool initialized;
    bool started;
} Output;

#define DEVICE_PROPERTY(id, scope) { id, kAudioObjectPropertyScope##scope, kAudioObjectPropertyElementMain }
static const AudioObjectPropertyAddress watched[] = {
    DEVICE_PROPERTY(kAudioDevicePropertyDeviceIsAlive, Global),
    DEVICE_PROPERTY(kAudioDevicePropertyStreamConfiguration, Output),
    DEVICE_PROPERTY(kAudioDevicePropertyNominalSampleRate, Global),
    DEVICE_PROPERTY(kAudioDevicePropertyBufferFrameSize, Global),
    DEVICE_PROPERTY(kAudioDevicePropertyLatency, Output),
    DEVICE_PROPERTY(kAudioDevicePropertySafetyOffset, Output),
    DEVICE_PROPERTY(kAudioDevicePropertyPreferredChannelLayout, Output),
};
#define CHECK(call) do { OSStatus result = (call); if (result != noErr) return result; } while (0)

static OSStatus unit_read(AudioUnit unit, AudioUnitPropertyID property, AudioUnitScope scope,
                          void *value, UInt32 size) {
    UInt32 bytes = size;
    CHECK(AudioUnitGetProperty(unit, property, scope, 0, value, &bytes));
    return size == bytes ? noErr : kAudio_ParamError;
}

static OSStatus device_read(AudioDeviceID device, AudioObjectPropertySelector selector,
                            AudioObjectPropertyScope scope, UInt32 *value) {
    AudioObjectPropertyAddress address = { selector, scope, kAudioObjectPropertyElementMain };
    UInt32 bytes = sizeof(*value);
    CHECK(AudioObjectGetPropertyData(device, &address, 0, NULL, &bytes, value));
    return bytes == sizeof(*value) ? noErr : kAudio_ParamError;
}

// On every return, including partial construction, *out belongs to the caller.
OSStatus mondrian_hal_create(const char *uid, UInt32 channels, double rate, Output **out) {
    if (!channels || channels > MaxChannels) return kAudio_ParamError;
    Output *s = calloc(1, sizeof(*s));
    if (!s) return kAudioUnitErr_FailedInitialization;
    *out = s;
    s->rate = rate;
    s->channels = channels;
    atomic_init(&s->invalidated, false);
    CFStringRef name = CFStringCreateWithCString(NULL, uid, kCFStringEncodingUTF8);
    if (!name) return kAudio_ParamError;
    const AudioObjectPropertyAddress translate =
        DEVICE_PROPERTY(kAudioHardwarePropertyTranslateUIDToDevice, Global);
    UInt32 bytes = sizeof(s->device);
    OSStatus status = AudioObjectGetPropertyData(kAudioObjectSystemObject, &translate,
        sizeof(name), &name, &bytes, &s->device);
    CFRelease(name);
    CHECK(status);
    if (bytes != sizeof(s->device) || s->device == kAudioObjectUnknown)
        return kAudioHardwareBadDeviceError;
    const AudioComponentDescription desc = {
        kAudioUnitType_Output, kAudioUnitSubType_HALOutput, kAudioUnitManufacturer_Apple, 0, 0
    };
    AudioComponent component = AudioComponentFindNext(NULL, &desc);
    if (!component) return kAudioUnitErr_FailedInitialization;
    CHECK(AudioComponentInstanceNew(component, &s->unit));
    CHECK(AudioUnitSetProperty(s->unit, kAudioOutputUnitProperty_CurrentDevice,
        kAudioUnitScope_Global, 0, &s->device, sizeof(s->device)));
    AudioStreamBasicDescription format = {
        .mSampleRate = rate, .mFormatID = kAudioFormatLinearPCM,
        .mFormatFlags = kAudioFormatFlagsNativeFloatPacked, .mBitsPerChannel = 32,
        .mBytesPerPacket = channels * 4, .mBytesPerFrame = channels * 4,
        .mFramesPerPacket = 1, .mChannelsPerFrame = channels,
    };
    return AudioUnitSetProperty(s->unit, kAudioUnitProperty_StreamFormat,
        kAudioUnitScope_Input, 0, &format, sizeof(format));
}

typedef union {
    AudioChannelLayout layout;
    unsigned char bytes[offsetof(AudioChannelLayout, mChannelDescriptions)
                        + MaxChannels * sizeof(AudioChannelDescription)];
} Layout;

OSStatus mondrian_hal_labels(const void *layout, UInt32 size, UInt32 channels, UInt32 *out) {
    const size_t header = offsetof(AudioChannelLayout, mChannelDescriptions);
    Layout storage;
    if (!channels || channels > MaxChannels || size < header || size > sizeof(storage))
        return kAudio_ParamError;
    memcpy(&storage, layout, size);
    AudioChannelLayoutTag tag = storage.layout.mChannelLayoutTag;
    if (tag != kAudioChannelLayoutTag_UseChannelDescriptions) {
        bool bitmap = tag == kAudioChannelLayoutTag_UseChannelBitmap;
        AudioFormatPropertyID property = bitmap ? kAudioFormatProperty_ChannelLayoutForBitmap
                                                 : kAudioFormatProperty_ChannelLayoutForTag;
        UInt32 key = bitmap ? storage.layout.mChannelBitmap : tag;
        size = sizeof(storage);
        CHECK(AudioFormatGetProperty(property, sizeof(key), &key, &size, &storage));
    }
    // ChannelLayoutForTag can preserve the standard tag while expanding
    // its descriptions. Validate the returned count and storage directly.
    if (size < header + channels * sizeof(AudioChannelDescription) || size > sizeof(storage) ||
        storage.layout.mNumberChannelDescriptions != channels) return kAudio_ParamError;
    for (UInt32 i = 0; i < channels; ++i) {
        AudioChannelDescription item;
        memcpy(&item, storage.bytes + header + i * sizeof(item), sizeof(item));
        out[i] = item.mChannelLabel;
    }
    return noErr;
}

OSStatus mondrian_hal_order(Output *s, UInt32 *unit, UInt32 *preferred) {
    AudioDeviceID device;
    AudioStreamBasicDescription hardware;
    CHECK(unit_read(s->unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global,
                    &device, sizeof(device)));
    CHECK(unit_read(s->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output,
                    &hardware, sizeof(hardware)));
    if (device != s->device || hardware.mChannelsPerFrame != s->channels ||
        hardware.mSampleRate != s->rate)
        return kAudioUnitErr_FormatNotSupported;
    Layout storage;
    UInt32 size = sizeof(storage);
    CHECK(AudioUnitGetProperty(s->unit, kAudioUnitProperty_AudioChannelLayout,
        kAudioUnitScope_Output, 0, &storage, &size));
    CHECK(mondrian_hal_labels(&storage, size, s->channels, unit));
    const AudioObjectPropertyAddress address =
        DEVICE_PROPERTY(kAudioDevicePropertyPreferredChannelLayout, Output);
    if (!AudioObjectHasProperty(device, &address)) {
        for (UInt32 i = 0; i < s->channels; ++i) preferred[i] = kAudioChannelLabel_Unknown;
        return noErr;
    }
    size = sizeof(storage);
    CHECK(AudioObjectGetPropertyData(device, &address, 0, NULL, &size, &storage));
    return mondrian_hal_labels(&storage, size, s->channels, preferred);
}

static OSStatus render(void *ref, AudioUnitRenderActionFlags *flags, const AudioTimeStamp *time,
                       UInt32 bus, UInt32 frames, AudioBufferList *buffers) {
    Output *s = ref;
    if (bus || !buffers || buffers->mNumberBuffers != 1 ||
        buffers->mBuffers[0].mNumberChannels != s->channels ||
        !buffers->mBuffers[0].mData || (uintptr_t)buffers->mBuffers[0].mData % _Alignof(float) ||
        (size_t)frames * s->channels * sizeof(float) != buffers->mBuffers[0].mDataByteSize ||
        !time || !(time->mFlags & kAudioTimeStampHostTimeValid)) {
        s->failed(s->context);
        return kAudio_ParamError;
    }
    AudioBuffer *buffer = &buffers->mBuffers[0];
    // HAL supplies writable storage, not necessarily initialized float objects.
    // Initialize before lending the region to Rust as a mutable sample slice.
    memset(buffer->mData, 0, buffer->mDataByteSize);
    if (atomic_load_explicit(&s->invalidated, memory_order_acquire)) {
        *flags |= kAudioUnitRenderAction_OutputIsSilence;
    } else if (frames) {
        s->render(s->context, buffer->mData, frames, time->mHostTime, s->latency);
    }
    return noErr;
}

OSStatus mondrian_hal_prepare(Output *s, const SInt32 *map, UInt32 *frames, void *context,
                             void (*fill)(void *, float *, UInt32, UInt64, UInt32),
                             void (*failed)(void *)) {
    s->context = context;
    s->render = fill;
    s->failed = failed;
    const UInt32 bytes = s->channels * sizeof(*map);
    CHECK(AudioUnitSetProperty(s->unit, kAudioOutputUnitProperty_ChannelMap,
        kAudioUnitScope_Input, 0, map, bytes));
    const AURenderCallbackStruct callback = { render, s };
    CHECK(AudioUnitSetProperty(s->unit, kAudioUnitProperty_SetRenderCallback,
        kAudioUnitScope_Input, 0, &callback, sizeof(callback)));
    CHECK(AudioUnitInitialize(s->unit));
    s->initialized = true;

    // A property change invalidates this exact proof. All listener delivery and
    // detach run on one private serial queue, including late queued notifications.
    s->notifications = dispatch_queue_create("mondrian.audio.device", DISPATCH_QUEUE_SERIAL);
    if (!s->notifications) return kAudioUnitErr_FailedInitialization;
    __block Output *target = s;
    s->detach = Block_copy(^{ target = NULL; });
    s->listener = Block_copy(^(UInt32 count, const AudioObjectPropertyAddress *addresses) {
        (void)count;
        (void)addresses;
        if (target) {
            atomic_store_explicit(&target->invalidated, true, memory_order_release);
            target->failed(target->context);
        }
    });
    for (unsigned i = 0; i < sizeof(watched)/sizeof(*watched); ++i) {
        if (!AudioObjectHasProperty(s->device, &watched[i])) continue;
        CHECK(AudioObjectAddPropertyListenerBlock(s->device, &watched[i], s->notifications, s->listener));
        s->watched |= 1u << i;
    }
    SInt32 actual[MaxChannels];
    CHECK(unit_read(s->unit, kAudioOutputUnitProperty_ChannelMap, kAudioUnitScope_Input,
                    actual, bytes));
    if (memcmp(actual, map, bytes)) return kAudioUnitErr_FormatNotSupported;
    UInt32 safety, latency;
    CHECK(device_read(s->device, kAudioDevicePropertyBufferFrameSize, kAudioObjectPropertyScopeGlobal, frames));
    CHECK(device_read(s->device, kAudioDevicePropertySafetyOffset, kAudioObjectPropertyScopeOutput, &safety));
    CHECK(device_read(s->device, kAudioDevicePropertyLatency, kAudioObjectPropertyScopeOutput, &latency));
    UInt64 total = (UInt64)*frames + safety + latency;
    if (!*frames || total > UINT32_MAX) return kAudio_ParamError;
    s->latency = (UInt32)total;
    return noErr;
}

OSStatus mondrian_hal_start(Output *s) {
    if (atomic_load_explicit(&s->invalidated, memory_order_acquire)) return kAudioHardwareBadDeviceError;
    CHECK(AudioOutputUnitStart(s->unit));
    s->started = true;
    return noErr;
}

OSStatus mondrian_hal_dispose(Output *s) {
    atomic_store_explicit(&s->invalidated, true, memory_order_release);
    if (s->notifications) {
        dispatch_sync(s->notifications, s->detach);
        for (unsigned i = 0; i < sizeof(watched)/sizeof(*watched); ++i)
            if (s->watched & (1u << i))
                AudioObjectRemovePropertyListenerBlock(s->device, &watched[i], s->notifications, s->listener);
        Block_release(s->listener);
        Block_release(s->detach);
        dispatch_release(s->notifications);
    }
    if (s->started) AudioOutputUnitStop(s->unit);
    if (s->initialized) AudioUnitUninitialize(s->unit);
    if (s->unit) CHECK(AudioComponentInstanceDispose(s->unit));
    free(s);
    return noErr;
}
