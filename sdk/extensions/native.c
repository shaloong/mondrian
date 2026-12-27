/* Native batch-transform service. The adapter owns stdin and stdout and
 * passes decoded, checked values to the guest; no host pointer crosses IPC. */
#include "native.h"
#include <math.h>
#include <locale.h>
#include <stdio.h>
#include <string.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#endif
#ifndef __cplusplus
#define static_assert _Static_assert
#endif
static_assert(sizeof(MdTransform) == 32 && sizeof(MdTiming) == 48, "batch v1 layout");

static int read_all(void *buffer, unsigned size) {
#ifdef _WIN32
    char *cursor = (char *)buffer;
    while (size) {
        DWORD count = 0;
        if (!ReadFile(GetStdHandle(STD_INPUT_HANDLE), cursor, size, &count, NULL) || !count)
            return 0;
        cursor += count;
        size -= count;
    }
    return 1;
#else
    return fread(buffer, 1, size, stdin) == size;
#endif
}
static int send_all(const char *text, unsigned size) {
#ifdef _WIN32
    while (size) {
        DWORD count = 0;
        if (!WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), text, size, &count, NULL) || !count)
            return 0;
        text += count;
        size -= count;
    }
    return 1;
#else
    return fwrite(text, 1, size, stdout) == size && fflush(stdout) == 0;
#endif
}
static int send(const char *text) { return send_all(text, (unsigned)strlen(text)); }
static uint64_t little(const unsigned char *data, unsigned size) {
    uint64_t result = 0;
    for (unsigned i = 0; i < size; ++i) result |= (uint64_t)data[i] << (8*i);
    return result;
}
static const unsigned lane_mask[] = {
    MD_POSITION, MD_POSITION, MD_SCALE, MD_SCALE, MD_ANCHOR, MD_ANCHOR, MD_ROTATION, MD_OPACITY
};

static int checked_visual(const MdTransform *transform, unsigned mask) {
    float values[8];
    memcpy(values, transform, sizeof(values));
    for (unsigned i = 0; i < 8; ++i) {
        uint32_t bits;
        memcpy(&bits, values+i, sizeof(bits));
        if (!isfinite(values[i]) || (!(mask & lane_mask[i]) && bits)) return 0;
    }
    return 1;
}

static int decode_visual(MdTransform *output, unsigned mask, const unsigned char *record) {
    float values[8];
    for (unsigned i = 0; i < 8; ++i) {
        uint32_t bits = (uint32_t)little(record+4*i, 4);
        memcpy(values+i, &bits, sizeof(bits));
    }
    memcpy(output, values, sizeof(values));
    return checked_visual(output, mask);
}

static int decode_time(MdTiming *output, unsigned mask, const unsigned char *record) {
    int64_t words[6];
    for (unsigned i = 0; i < 6; ++i) {
        uint64_t bits = little(record+8*i, 8);
        memcpy(words+i, &bits, sizeof(bits));
    }
    for (unsigned i = 0; i < 3; ++i) {
        const unsigned present = mask & (MD_START << i);
        if (present ? words[2*i+1] <= 0 : words[2*i] || words[2*i+1]) return 0;
    }
    memcpy(output, words, sizeof(words));
    return 1;
}

static int worker(void) {
    unsigned char header[12];
    MdTransform inputs[MD_MAX_ROWS] = {0};
    MdTiming timing[MD_MAX_ROWS] = {0};
    MdProposal proposals[MD_MAX_ROWS] = {0};
    char entry[65], extra;
    if (!send("MXP1\017batch-transform")) return 1;
    if (!read_all(header, sizeof(header)) || memcmp(header, "MXB1", 4) || header[7]) return 2;
    const unsigned count = header[4], reads = header[5], writes = header[6];
    const unsigned timed = reads & (MD_START | MD_END | MD_DURATION);
    const uint64_t length = little(header+8, 4);
    if (!count || count > MD_MAX_ROWS || !reads || !writes || writes >= MD_START
        || !length || length >= sizeof(entry)) return 2;
    unsigned char visual[MD_MAX_ROWS * 32], time[MD_MAX_ROWS * 48];
    if (!read_all(visual, count*32)) return 2;
    for (unsigned row = 0; row < count; ++row)
        if (!decode_visual(inputs+row, reads, visual+row*32)) return 2;
    if (timed) {
        if (!read_all(time, count*48)) return 2;
        for (unsigned row = 0; row < count; ++row)
            if (!decode_time(timing+row, timed, time+row*48)) return 2;
    }
    if (!read_all(entry, (unsigned)length) || read_all(&extra, 1)) return 2;
    entry[length] = 0;
    for (unsigned i = 0; i < length; ++i) {
        char c = entry[i];
        if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
              (c >= '0' && c <= '9') || c == '-' || c == '_')) return 2;
    }
    const MdBatch batch = {count, reads, writes, inputs, timed ? timing : NULL};
    if (md_native_propose(entry, &batch, proposals) != 0)
        return send("{\"status\":\"rejected\",\"diagnostic\":\"native entry rejected\",\"output\":\"\"}") ? 0 : 3;
    for (unsigned row = 0; row < count; ++row)
        if (proposals[row].fields != writes || !checked_visual(&proposals[row].values, writes))
            return send("{\"status\":\"rejected\",\"diagnostic\":\"invalid native proposal\",\"output\":\"\"}") ? 0 : 3;
    if (!setlocale(LC_NUMERIC, "C")) return 3;
    char response[8192];
    const char prefix[] = "{\"status\":\"completed\",\"values\":[";
    const char suffix[] = "],\"output\":\"\"}";
    unsigned size = (unsigned)sizeof(prefix)-1;
    memcpy(response, prefix, size);
    for (unsigned row = 0; row < count; ++row) {
        float values[8];
        memcpy(values, &proposals[row].values, sizeof(values));
        for (unsigned lane = 0; lane < 8; ++lane) {
            int n = snprintf(response+size, sizeof(response)-size, "%s%.9g",
                row || lane ? "," : "", (double)values[lane]);
            if (n <= 0 || (unsigned)n >= sizeof(response)-size) return 3;
            size += (unsigned)n;
        }
    }
    if (sizeof(suffix)-1 > sizeof(response)-size) return 3;
    memcpy(response+size, suffix, sizeof(suffix)-1);
    return send_all(response, size + (unsigned)sizeof(suffix)-1) ? 0 : 3;
}

#ifdef _WIN32
int WINAPI wWinMain(HINSTANCE h, HINSTANCE prev, PWSTR command, int show) {
    (void)h; (void)prev; (void)command; (void)show;
    return worker();
}
#else
int main(void) { return worker(); }
#endif
