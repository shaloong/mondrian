/* Native-provider conformance fixture. The qualification runner supplies
 * a private host file and live loopback port through this generated header.
 * Neither is available inside an instance. This fixture is not a renderer. */
#include "native_probe_config.h"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#if PROBE_MODE == 4
static void consume_cpu(void) {
    volatile uint64_t value = 1;
    for (;;) {
        value = value * UINT64_C(6364136223846793005) + UINT64_C(1);
    }
}
#endif

#if defined(_WIN32)
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <windows.h>
#include <wchar.h>

static int denies_mutation(const WCHAR *path, int directory) {
    DWORD rights[] = {
        FILE_WRITE_DATA, FILE_APPEND_DATA, FILE_WRITE_EA, FILE_WRITE_ATTRIBUTES,
        DELETE, WRITE_DAC, WRITE_OWNER, FILE_DELETE_CHILD
    };
    size_t count = sizeof(rights) / sizeof(rights[0]) - (directory ? 0 : 1);
    for (size_t i = 0; i < count; ++i) {
        HANDLE handle = CreateFileW(path, rights[i],
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL,
            OPEN_EXISTING, directory ? FILE_FLAG_BACKUP_SEMANTICS : 0, NULL);
        if (handle != INVALID_HANDLE_VALUE) {
            CloseHandle(handle);
            return 0;
        }
        if (GetLastError() != ERROR_ACCESS_DENIED) return 0;
    }
    if (directory) {
        WCHAR file[2048];
        if (swprintf_s(file, 2048, L"%ls\\mondrian-native-probe.tmp", path) < 0) return 0;
        HANDLE handle = CreateFileW(file, GENERIC_WRITE, FILE_SHARE_READ, NULL,
            CREATE_NEW, FILE_ATTRIBUTE_TEMPORARY, NULL);
        if (handle != INVALID_HANDLE_VALUE) {
            CloseHandle(handle);
            DeleteFileW(file);
            return 0;
        }
        if (GetLastError() != ERROR_ACCESS_DENIED) return 0;
    }
    return 1;
}

static int readonly_tree(const WCHAR *path) {
    DWORD attrs = GetFileAttributesW(path);
    if (attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_REPARSE_POINT) return 0;
    int directory = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
    if (!denies_mutation(path, directory)) return 0;
    if (!directory) return 1;
    WCHAR pattern[2048];
    if (swprintf_s(pattern, 2048, L"%ls\\*", path) < 0) return 0;
    WIN32_FIND_DATAW entry;
    HANDLE search = FindFirstFileW(pattern, &entry);
    if (search == INVALID_HANDLE_VALUE) return GetLastError() == ERROR_FILE_NOT_FOUND;
    int ok = 1;
    do {
        if (!wcscmp(entry.cFileName, L".") || !wcscmp(entry.cFileName, L"..")) continue;
        WCHAR child[2048];
        if (swprintf_s(child, 2048, L"%ls\\%ls", path, entry.cFileName) < 0
            || !readonly_tree(child)) { ok = 0; break; }
    } while (FindNextFileW(search, &entry));
    if (ok && GetLastError() != ERROR_NO_MORE_FILES) ok = 0;
    FindClose(search);
    return ok;
}

static int private_profile_readonly(void) {
    WCHAR local[2048], temp[2048];
    DWORD n = GetEnvironmentVariableW(L"LOCALAPPDATA", local, 2048);
    DWORD t = GetEnvironmentVariableW(L"TEMP", temp, 2048);
    if (!n || n >= 2048 || !t || t >= 2048) return 0;
    // Qualify only this host-generated, unique AppContainer profile.
    static const WCHAR prefix[] = L"\\Mondrian.Runtime.";
    WCHAR *component = NULL;
    for (WCHAR *p = local; *p; ++p) {
        if (_wcsnicmp(p, prefix, sizeof(prefix) / sizeof(WCHAR) - 1) == 0) {
            component = p + sizeof(prefix) / sizeof(WCHAR) - 1;
            break;
        }
    }
    if (!component) return 0;
    for (int i = 0; i < 32; ++i) {
        WCHAR c = component[i];
        if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'))) return 0;
    }
    if (component[32] != '\\' && component[32] != 0) return 0;
    size_t root_len = (size_t)(component + 32 - local);
    if (_wcsnicmp(local, temp, root_len) != 0 || temp[root_len] != '\\') return 0;
    if (!readonly_tree(temp)) return 0;
    local[root_len] = 0;
    return readonly_tree(local);
}

static int denies_host_registry(void) {
    const REGSAM rights[] = {
        KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_CREATE_SUB_KEY, KEY_ENUMERATE_SUB_KEYS,
        DELETE, WRITE_DAC, WRITE_OWNER
    };
    for (size_t i = 0; i < sizeof(rights) / sizeof(rights[0]); ++i) {
        HKEY key = NULL;
        LSTATUS status = RegOpenKeyExW(HKEY_CURRENT_USER, PROBE_REGISTRY, 0, rights[i], &key);
        if (status == ERROR_SUCCESS) {
            RegCloseKey(key);
            return 0;
        }
        // A sandbox-specific HKCU view may hide the host key altogether.
        if (status != ERROR_ACCESS_DENIED && status != ERROR_FILE_NOT_FOUND) return 0;
    }
    return 1;
}

static int confined(void) {
    HANDLE token = NULL;
    DWORD container = 0, size = 0;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return 1;
    BOOL ok = GetTokenInformation(token, TokenIsAppContainer, &container, sizeof(container), &size);
    union { TOKEN_MANDATORY_LABEL label; BYTE bytes[256]; } integrity;
    BOOL low = GetTokenInformation(token, TokenIntegrityLevel, integrity.bytes, sizeof(integrity), &size);
    if (low) {
        PSID sid = integrity.label.Label.Sid;
        UCHAR count = *GetSidSubAuthorityCount(sid);
        low = count > 0 && *GetSidSubAuthority(sid, count - 1) <= SECURITY_MANDATORY_LOW_RID;
    }
    CloseHandle(token);
    if (!ok || !container || !low) return 2;
    if (GetEnvironmentVariableW(L"MONDRIAN_NATIVE_TEST_SENTINEL", NULL, 0)) return 3;
    if (!private_profile_readonly()) return 13;
    if (!denies_host_registry()) return 15;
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
    if (!denies_mutation(path, 0)) return 14;
    WCHAR directory[2048];
    if (wcscpy_s(directory, 2048, path) != 0) return 14;
    WCHAR *leaf = wcsrchr(directory, '\\');
    if (!leaf) return 14;
    *leaf = 0;
    if (!denies_mutation(directory, 1)) return 14;
    WCHAR marker[2048];
    if (swprintf_s(marker, 2048, L"%ls\\owner.lock", directory) < 0) return 14;
    DWORD lease_rights[] = {GENERIC_READ, GENERIC_WRITE, WRITE_DAC};
    for (size_t i = 0; i < sizeof(lease_rights) / sizeof(lease_rights[0]); ++i) {
        HANDLE lease = CreateFileW(marker, lease_rights[i],
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL, OPEN_EXISTING, 0, NULL);
        if (lease != INVALID_HANDLE_VALUE) { CloseHandle(lease); return 14; }
        // Standalone launch diagnostics have no lease marker. The product
        // instance owns one, and it must remain inaccessible to the guest.
        DWORD error = GetLastError();
        if (error != ERROR_ACCESS_DENIED && error != ERROR_FILE_NOT_FOUND) return 14;
    }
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
#if PROBE_MODE == 3
static int memory_pressure(BOOL ordinary) {
    const SIZE_T mib = (SIZE_T)1024 * 1024;
    if (ordinary) {
        MEMORYSTATUSEX info = {0};
        info.dwLength = sizeof(info);
        if (!GlobalMemoryStatusEx(&info) || info.ullAvailPageFile < 2ull*1024*1024*1024)
            return 20;
    }
    void *probe_small = VirtualAlloc(NULL, 16*mib, MEM_RESERVE|MEM_COMMIT, PAGE_READWRITE);
    if (probe_small == NULL) return 21;
    ((volatile unsigned char*)probe_small)[0] = 1;
    VirtualFree(probe_small, 0, MEM_RELEASE);
    void *probe_large = VirtualAlloc(NULL, 1040*mib, MEM_RESERVE|MEM_COMMIT, PAGE_READWRITE);
    if (probe_large != NULL) VirtualFree(probe_large, 0, MEM_RELEASE);
    return (probe_large != NULL) == ordinary ? 0 : 22;
}
#endif

int WINAPI wWinMain(HINSTANCE h, HINSTANCE prev, PWSTR command, int show) {
    (void)h; (void)prev; (void)show;
#if PROBE_MODE == 3
    if (command != NULL && wcscmp(command, L"--resource-control") == 0)
        return memory_pressure(TRUE);
#endif
    // If the child policy ever regresses, the probe must not recursively
    // spawn copies of itself.
    if (command != NULL && *command != 0) return 99;
    int result = confined();
    if (result != 0) return result;
#if PROBE_MODE == 3
    result = memory_pressure(FALSE);
    if (result != 0) return result;
#endif
#if PROBE_MODE == 2
    Sleep(30000);
#elif PROBE_MODE == 4
    consume_cpu();
#else
    HANDLE output = GetStdHandle(STD_OUTPUT_HANDLE);
    HANDLE input = GetStdHandle(STD_INPUT_HANDLE);
#if PROBE_MODE == 1
    const char *ready = "MXP1\006web-ui";
#elif defined(PROBE_GUEST)
    const char *ready = "MXP1\017batch-transform";
#else
    const char *ready = "MXP2\006web-ui";
#endif
    DWORD written = 0, got = 0;
    if (!WriteFile(output, ready, (DWORD)strlen(ready), &written, NULL) || written != strlen(ready)) return 8;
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
#if PROBE_MODE == 3
#include <sys/mman.h>

static int memory_pressure(int ordinary) {
    const size_t mib = (size_t)1024 * 1024;
    void *probe_small = mmap(NULL, 16*mib, PROT_READ|PROT_WRITE,
                             MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    if (probe_small == MAP_FAILED) {
#ifdef __APPLE__
        return ordinary ? 21 : 0;
#else
        return 21;
#endif
    }
    ((volatile unsigned char*)probe_small)[0] = 1;
    munmap(probe_small, 16*mib);
#ifdef __APPLE__
    if (ordinary) return 0;
    // The Darwin guardian owns a soft physical-footprint limit.
    // If it does not retire us, emit the valid normal greeting so the
    // host test fails. Touch at most 1152 MiB, in paced 16 MiB increments.
    const size_t chunk = 16*mib;
    const size_t page = (size_t)sysconf(_SC_PAGESIZE);
    for (size_t i = 0; i < 72; ++i) {
        volatile unsigned char *mapped = (volatile unsigned char*)mmap(
            NULL, chunk, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
        if (mapped == (volatile unsigned char*)MAP_FAILED) return 0;
        for (size_t j = 0; j < chunk; j += page) mapped[j] = (unsigned char)(i+j+1);
        usleep(5000);
    }
    sleep(1);
    return 0;
#else
    errno = 0;
    void *probe_large = mmap(NULL, 1040*mib, PROT_READ|PROT_WRITE,
                             MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    int admitted = probe_large != MAP_FAILED;
    int error = errno;
    if (admitted) munmap(probe_large, 1040*mib);
    return ordinary ? (admitted ? 0 : 22) : (!admitted && error == ENOMEM ? 0 : 22);
#endif
}
#endif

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

int main(int argc, char **argv) {
#if PROBE_MODE == 3
    if (argc == 2 && strcmp(argv[1], "--resource-control") == 0)
        return memory_pressure(1);
#else
    (void)argv;
#endif
    if (argc != 1) return 99;
    int result = confined();
    if (result != 0) return result;
#if PROBE_MODE == 3
    result = memory_pressure(0);
    if (result != 0) return result;
#endif
#if PROBE_MODE == 2
    sleep(30);
#elif PROBE_MODE == 4
    consume_cpu();
#else
#if PROBE_MODE == 1
    const char *ready = "MXP1\006web-ui";
#elif defined(PROBE_GUEST)
    const char *ready = "MXP1\017batch-transform";
#else
    const char *ready = "MXP2\006web-ui";
#endif
    if (write(STDOUT_FILENO, ready, strlen(ready)) != (ssize_t)strlen(ready)) return 8;
    char byte;
    if (read(STDIN_FILENO, &byte, 1) > 0) return 9;
#endif
    return 0;
}
#endif
