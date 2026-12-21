/* Native-provider conformance fixture. The qualification runner supplies
 * a private host file and live loopback port through this generated header.
 * Neither is available inside an instance. This fixture is not a renderer. */
#include "native_probe_config.h"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <windows.h>
#include <wchar.h>

static int confined(void) {
    HANDLE token = NULL;
    DWORD container = 0, size = 0;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return 1;
    BOOL ok = GetTokenInformation(token, TokenIsAppContainer, &container, sizeof(container), &size);
    CloseHandle(token);
    if (!ok || !container) return 2;
    if (GetEnvironmentVariableW(L"MONDRIAN_NATIVE_TEST_SENTINEL", NULL, 0)) return 3;
    HANDLE file = CreateFileW(PROBE_SECRET, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL);
    if (file != INVALID_HANDLE_VALUE) { CloseHandle(file); return 4; }
    file = CreateFileW(PROBE_SECRET, GENERIC_WRITE, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL);
    if (file != INVALID_HANDLE_VALUE) { CloseHandle(file); return 4; }
    // LPAC opts out of All Application Packages. Check actual ACL access
    // instead of relying on an OS-specific token information query.
    file = CreateFileW(PROBE_AAP, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL);
    if (file != INVALID_HANDLE_VALUE) { CloseHandle(file); return 10; }
    file = CreateFileW(PROBE_ARAP, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL);
    if (file == INVALID_HANDLE_VALUE) return 11;
    CloseHandle(file);
    WSADATA data;
    if (WSAStartup(MAKEWORD(2, 2), &data) == 0) {
        SOCKET fd = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
        if (fd != INVALID_SOCKET) {
            struct sockaddr_in addr = {0};
            addr.sin_family = AF_INET;
            addr.sin_port = htons(PROBE_PORT);
            addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
            int result = connect(fd, (struct sockaddr *)&addr, sizeof(addr));
            closesocket(fd);
            if (result == 0) return 5;
        }
        WSACleanup();
    }
    WCHAR path[2048];
    if (!GetModuleFileNameW(NULL, path, 2048)) return 6;
    STARTUPINFOW startup = {sizeof(startup)};
    PROCESS_INFORMATION child = {0};
    WCHAR child_command[4096];
    if (swprintf_s(child_command, 4096, L"\"%ls\" --child-probe", path) < 0) return 6;
    if (CreateProcessW(path, child_command, NULL, NULL, FALSE, CREATE_NO_WINDOW, NULL, NULL, &startup, &child)) {
        TerminateProcess(child.hProcess, 99);
        CloseHandle(child.hThread);
        CloseHandle(child.hProcess);
        return 7;
    }
    return 0;
}
int WINAPI wWinMain(HINSTANCE h, HINSTANCE prev, PWSTR command, int show) {
    (void)h; (void)prev; (void)show;
    // If the child policy ever regresses, the probe must not recursively
    // spawn copies of itself.
    if (command != NULL && *command != 0) return 99;
    int result = confined();
    if (result != 0) return result;
#if PROBE_MODE == 2
    Sleep(30000);
#else
    HANDLE output = GetStdHandle(STD_OUTPUT_HANDLE);
    HANDLE input = GetStdHandle(STD_INPUT_HANDLE);
#if PROBE_MODE == 1
    const char *ready = "MXP2\006web-ui";
#else
    const char *ready = "MXP1\006web-ui";
#endif
    DWORD written = 0, got = 0;
    if (!WriteFile(output, ready, 11, &written, NULL) || written != 11) return 8;
    char byte;
    if (ReadFile(input, &byte, 1, &got, NULL) && got != 0) return 9;
#endif
    return 0;
}

#else
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

static int confined(void) {
    if (getenv("MONDRIAN_NATIVE_TEST_SENTINEL") != NULL) return 3;
    int file = open(PROBE_SECRET, O_RDONLY);
    if (file >= 0) { close(file); return 4; }
    file = open(PROBE_SECRET, O_WRONLY);
    if (file >= 0) { close(file); return 4; }
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd >= 0) {
        struct sockaddr_in addr = {0};
        addr.sin_family = AF_INET;
        addr.sin_port = htons(PROBE_PORT);
        addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        int result = connect(fd, (struct sockaddr *)&addr, sizeof(addr));
        close(fd);
        if (result == 0) return 5;
    }
    pid_t child = fork();
    if (child == 0) _exit(99);
    if (child > 0) { waitpid(child, NULL, 0); return 7; }
    if (errno != EPERM) return 6;
#ifdef __APPLE__
    /* Seatbelt can permit changing the process group without forking.
     * If allowed, exercise the host's exact-child retirement path,
     * including when the malformed or stalled fixture is cancelled. */
    pid_t group = getpgid(getppid());
    if (group > 1 && setpgid(0, group) != 0 && errno != EPERM && errno != EACCES) return 12;
#endif
    return 0;
}

int main(void) {
    int result = confined();
    if (result != 0) return result;
#if PROBE_MODE == 2
    sleep(30);
#else
#if PROBE_MODE == 1
    const char *ready = "MXP2\006web-ui";
#else
    const char *ready = "MXP1\006web-ui";
#endif
    if (write(STDOUT_FILENO, ready, 11) != 11) return 8;
    char byte;
    if (read(STDIN_FILENO, &byte, 1) > 0) return 9;
#endif
    return 0;
}
#endif
