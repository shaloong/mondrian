/* Independently implemented public batch-transform service fixture.
 * The test language has four explicit commands; it is not an interpreter. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <wchar.h>
static int input(char *buf, unsigned len) {
    DWORD got;
    return ReadFile(GetStdHandle(STD_INPUT_HANDLE), buf, len, &got, NULL) ? (int)got : 0;
}
static int output(const char *buf, unsigned len) {
    DWORD got;
    return WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), buf, len, &got, NULL) ? (int)got : 0;
}
static void stall(void) { Sleep(30000); }
#else
#include <unistd.h>
static int input(char *buf, unsigned len) { return (int)read(STDIN_FILENO, buf, len); }
static int output(const char *buf, unsigned len) { return (int)write(STDOUT_FILENO, buf, len); }
static void stall(void) { sleep(30); }
#endif
static int read_all(void *bytes, unsigned len) {
    char *buf = bytes;
    while (len) {
        int n = input(buf, len);
        if (n <= 0) return 0;
        buf += n;
        len -= (unsigned)n;
    }
    return 1;
}
static int send_all(const char *buf, unsigned len) {
    while (len) {
        int n = output(buf, len);
        if (n <= 0) return 0;
        buf += n;
        len -= (unsigned)n;
    }
    return 1;
}
static int send_text(const char *text) { return send_all(text, (unsigned)strlen(text)); }
static uint64_t le(const unsigned char *bytes, unsigned len) {
    uint64_t n = 0;
    for (unsigned i = 0; i < len; ++i) n |= (uint64_t)bytes[i] << (8u*i);
    return n;
}
static float f32(const unsigned char *bytes) {
    uint32_t bits = (uint32_t)le(bytes, 4);
    float value;
    memcpy(&value, &bits, 4);
    return value;
}
#ifdef BUNDLE_PROBE
/* Validate real, signed sibling resources and read-only payload authority
 * before sending the public service greeting. */
#ifdef _WIN32
static int check_bundle(void) {
    wchar_t path[32768];
    DWORD size=GetModuleFileNameW(NULL,path,32768);
    if (!size || size>=32740) return 0;
    wchar_t *leaf=wcsrchr(path,L'\\');
    if(!leaf) return 0;
    ++leaf;
    wcscpy(leaf,L"data.txt");
    HANDLE file=CreateFileW(path,GENERIC_READ,FILE_SHARE_READ,NULL,OPEN_EXISTING,0,NULL);
    if(file==INVALID_HANDLE_VALUE)return 0;
    char data[16];DWORD got=0;
    BOOL ok=ReadFile(file,data,sizeof(data),&got,NULL);
    CloseHandle(file);
    if(!ok || got!=sizeof(data) || memcmp(data,"verified payload",16))return 0;
    file=CreateFileW(path,GENERIC_WRITE,FILE_SHARE_READ,NULL,OPEN_EXISTING,0,NULL);
    if(file!=INVALID_HANDLE_VALUE){CloseHandle(file);return 0;}
    wcscpy(leaf,L"new.txt");
    file=CreateFileW(path,GENERIC_WRITE,0,NULL,CREATE_NEW,0,NULL);
    if(file!=INVALID_HANDLE_VALUE){CloseHandle(file);return 0;}
    wcscpy(leaf,L"..\\reserved");
    file=CreateFileW(path,GENERIC_READ,FILE_SHARE_READ,NULL,OPEN_EXISTING,0,NULL);
    if(file!=INVALID_HANDLE_VALUE){CloseHandle(file);return 0;}
    return 1;
}
#else
#include <fcntl.h>
static int check_bundle(const char *program) {
    char path[4096];
    const char *leaf=strrchr(program,'/');
    if(!leaf || leaf-program>4000)return 0;
    unsigned length=(unsigned)(leaf-program)+1;
    memcpy(path,program,length);
    strcpy(path+length,"data.txt");
    int fd=open(path,O_RDONLY);
    if(fd<0)return 0;
    char data[16];
    int n=(int)read(fd,data,sizeof(data));
    close(fd);
    if(n!=sizeof(data)||memcmp(data,"verified payload",16))return 0;
    fd=open(path,O_WRONLY);
    if(fd>=0){close(fd);return 0;}
    strcpy(path+length,"new.txt");
    fd=open(path,O_WRONLY|O_CREAT|O_EXCL,0600);
    if(fd>=0){close(fd);return 0;}
    strcpy(path+length,"../reserved");
    fd=open(path,O_RDONLY);
    if(fd>=0){close(fd);return 0;}
    return 1;
}
#endif
#endif

static int worker(void) {
    unsigned char header[12], visual[2][32], time[2][48];
    char source[128], reply[256], extra;
    if (!send_all("MXP1\017batch-transform", 20)) return 1;
    if (!read_all(header, sizeof(header)) || memcmp(header, "MXB1", 4)
        || header[4] != 2 || header[5] != (2|32) || header[6] != 2 || header[7] > 1)
        return 2;
    uint64_t length = le(header+8, 4);
    if (!length || length >= sizeof(source) || !read_all(visual, sizeof(visual))
        || !read_all(time, sizeof(time)) || !read_all(source, (unsigned)length) || input(&extra, 1))
        return 3;
    source[length] = 0;
    unsigned first = 2;
    for (unsigned i = 0; i < 2; ++i) {
        /* Every lane/word except declared scale and exact timeline_start is absent. */
        for (unsigned j = 0; j < 32; ++j)
            if ((j < 8 || j >= 16) && visual[i][j]) return 4;
        for (unsigned j = 16; j < 48; ++j)
            if (time[i][j]) return 5;
        uint64_t numerator = le(time[i], 8), denominator = le(time[i]+8, 8);
        if (!denominator || numerator > INT64_MAX || denominator > INT64_MAX) return 6;
        if (numerator == 0) first = i;
    }
    if (first >= 2 || !le(time[1-first], 8)) return 7;
    if (!strcmp(source, "stall")) { stall(); return 8; }
    if (!strcmp(source, "reject"))
        return send_text("{\"status\":\"rejected\",\"diagnostic\":\"fixture rejection\",\"output\":\"ran\"}") ? 0 : 9;
    if (!strcmp(source, "invalid"))
        return send_text("{\"status\":\"completed\",\"values\":[1],\"output\":\"\"}") ? 0 : 9;
    if (strcmp(source, "match-earliest-scale")) return 10;
    float sx = f32(visual[first]+8), sy = f32(visual[first]+12);
    int n = snprintf(reply, sizeof(reply),
        "{\"status\":\"completed\",\"values\":[0,0,%.9g,%.9g,0,0,0,0,0,0,%.9g,%.9g,0,0,0,0],\"output\":\"fixture\"}",
        (double)sx, (double)sy, (double)sx, (double)sy);
    return n > 0 && n < sizeof(reply) && send_all(reply, (unsigned)n) ? 0 : 11;
}
#ifdef _WIN32
int WINAPI wWinMain(HINSTANCE h, HINSTANCE prev, PWSTR command, int show) {
    (void)h; (void)prev; (void)command; (void)show;
#ifdef BUNDLE_PROBE
    if(!check_bundle())return 12;
#endif
    return worker();
}
#else
int main(int argc,char **argv) {
    (void)argc;
#ifdef BUNDLE_PROBE
    if(!check_bundle(argv[0]))return 12;
#else
    (void)argv;
#endif
    return worker();
}
#endif
