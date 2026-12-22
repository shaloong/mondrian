/* Independent protocol fixture for the public native Web renderer service.
 * It paints deterministic pixels and controls, and can deliberately violate
 * the contract. No host API or browser implementation is linked. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
static int read_bytes(char *data, unsigned length) {
    DWORD got = 0;
    return ReadFile(GetStdHandle(STD_INPUT_HANDLE), data, length, &got, NULL) ? (int)got : 0;
}
static int write_bytes(const char *data, unsigned length) {
    DWORD got = 0;
    return WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), data, length, &got, NULL) ? (int)got : 0;
}
static void stall(void) { Sleep(30000); }
#else
#include <unistd.h>
static int read_bytes(char *data, unsigned length) {
    return (int)read(STDIN_FILENO, data, length);
}
static int write_bytes(const char *data, unsigned length) {
    return (int)write(STDOUT_FILENO, data, length);
}
static void stall(void) { sleep(30); }
#endif

static int send_bytes(const void *data, unsigned length) {
    const char *cursor = data;
    while (length > 0) {
        int count = write_bytes(cursor, length);
        if (count <= 0) return 0;
        cursor += count;
        length -= (unsigned)count;
    }
    return 1;
}

static int send_u32(uint32_t n) {
    unsigned char bytes[4] = {n & 255, (n >> 8) & 255, (n >> 16) & 255, n >> 24};
    return send_bytes(bytes, sizeof(bytes));
}

static int header(uint32_t pixels, uint32_t layout) {
    return send_bytes("MWP3", 4) && send_u32(pixels) && send_u32(layout);
}

static int line(char *out, unsigned capacity) {
    static char input[4096];
    static unsigned position, available;
    unsigned length = 0;
    while (length + 1 < capacity) {
        if (position == available) {
            int count = read_bytes(input, sizeof(input));
            if (count <= 0) return length == 0 ? 0 : -1;
            position = 0;
            available = (unsigned)count;
        }
        char byte = input[position++];
        if (byte == '\n') {
            out[length] = 0;
            return 1;
        }
        out[length++] = byte;
    }
    return -1;
}

static int renderer(void) {
    static char request[128 * 1024];
    static unsigned char row[4096 * 4];
#if PROBE_MODE >= 4
    static const char dynamic_layout[] = "{\"buttons\":[[0,[0.1,0.1,0.9,0.45],false],[1,[0.1,0.55,0.9,0.9],false]],"
        "\"guest\":[{\"id\":1,\"bounds\":[0.1,0.46,0.9,0.54],\"label\":\"Guest toggle\",\"enabled\":true,\"control\":{\"kind\":\"button\"}}],\"top\":0,\"limit\":0}";
    int dirty = 0, dynamic = 0;
#endif
    static const char layout[] = "{\"buttons\":[[0,[0.1,0.1,0.9,0.45],false],[1,[0.1,0.55,0.9,0.9],false]],\"top\":0,\"limit\":0}";
    unsigned frame = 0, width = 0, height = 0;
    if (!send_bytes("MXP2\006web-ui", 11)) return 1;
    for (;;) {
        int next = line(request, sizeof(request));
        if (next <= 0) return next != 0;
#if PROBE_MODE == 3
        stall();
        return 3;
#endif
#if PROBE_MODE == 2
        send_bytes("BAD!", 4);
        return 2;
#endif
#if PROBE_MODE >= 4
        if (strstr(request, "\"guest_input\":")) {
            if (!frame || !dynamic || !strstr(request, "\"id\":1") || !strstr(request, "\"kind\":\"activate\"")) return 10;
#if PROBE_MODE == 5
            if (!header(5, 0) || !send_bytes("halve", 5)) return 11;
#else
            dirty = 1;
            if (!header(0, 0)) return 11;
#endif
            continue;
        }
        if (strstr(request, "\"probe\":")) {
            if (!frame || !dynamic) return 12;
            if (!dirty && !strstr(request, "\"probe\":true")) {
                if (!header(0, 0)) return 12;
                continue;
            }
            dirty = 0;
            goto paint;
        }
#endif
        char *click = strstr(request, "\"click\":[[");
        if (click) {
            float x1, y1, x2, y2;
            if (sscanf(click, "\"click\":[[%f,%f],[%f,%f]]", &x1, &y1, &x2, &y2) != 4) return 4;
            int first = x1 >= 0.1f && x1 <= 0.9f && x2 >= 0.1f && x2 <= 0.9f
                && y1 >= 0.1f && y1 <= 0.45f && y2 >= 0.1f && y2 <= 0.45f;
#if PROBE_MODE == 1
            first = 1;
#endif
            unsigned length = first ? 5 : 0;
            if (!header(length, 0) || !send_bytes("halve", length)) return 5;
            continue;
        }
        if (frame == 0) {
            if (!strstr(request, "\"document\":") || !strstr(request, "\"bridge\":")) return 9;
#if PROBE_MODE >= 4
            dynamic = strstr(request, "\"guest\":") != NULL;
#endif
        } else if (strstr(request, "\"document\":") || strstr(request, "\"bridge\":") || strstr(request, "\"guest\":")) return 9;
        char *size = strstr(request, "\"size\":[");
        if (!size || sscanf(size, "\"size\":[%u,%u]", &width, &height) != 2
                || !width || !height || width > 4096 || height > 4096) return 6;
#if PROBE_MODE >= 4
paint:
        ;
        const char *current_layout = dynamic ? dynamic_layout : layout;
#else
        const char *current_layout = layout;
#endif
        unsigned layout_size = (unsigned)strlen(current_layout);
        if (!header(width * height * 4, layout_size)
                || !send_bytes(current_layout, layout_size)) return 7;
        for (unsigned x = 0; x < width; ++x) {
            row[x * 4] = 12;
            row[x * 4 + 1] = 34;
            row[x * 4 + 2] = 56;
            row[x * 4 + 3] = 255;
        }
        ++frame;
        row[0] = (unsigned char)frame;
        if (!send_bytes(row, width * 4)) return 8;
        row[0] = 12;
        for (unsigned y = 1; y < height; ++y)
            if (!send_bytes(row, width * 4)) return 8;
    }
}

#ifdef _WIN32
int WINAPI wWinMain(HINSTANCE h, HINSTANCE prev, PWSTR command, int show) {
    (void)h; (void)prev; (void)command; (void)show;
    return renderer();
}
#else
int main(void) { return renderer(); }
#endif
