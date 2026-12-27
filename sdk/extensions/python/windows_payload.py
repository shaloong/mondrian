"""Prepare PE DLLs for the headless, low-privilege native provider.

LPAC cannot activate desktop DLL manifests on the supported Windows
runtime. The publisher builds and signs a private payload; source
distribution and wheel files are left intact. Inspect resources without
executing their code and reject manifests that require other assemblies
or registrations.
"""
import ctypes as C
from ctypes import wintypes as W
import xml.etree.ElementTree as ET


RT_MANIFEST = 24
DLL_MANIFEST = 2
RESOURCE_ENUM_LN = 1
LOAD_LIBRARY_AS_RESOURCE = 0x40 | 0x20
RESOURCE_NOT_FOUND = (1812, 1813, 1814, 1815)
ASSEMBLY = "{urn:schemas-microsoft-com:asm.v1}"
TRUST = "{urn:schemas-microsoft-com:asm.v3}"
COMPATIBILITY = "{urn:schemas-microsoft-com:compatibility.v1}"
ENUM_LANGUAGE = C.WINFUNCTYPE(W.BOOL, W.HMODULE, C.c_void_p, C.c_void_p, W.WORD, C.c_ssize_t)
KERNEL = C.WinDLL("kernel32", use_last_error=True)


def api(name, result, *args):
    function = getattr(KERNEL, name)
    function.restype = result
    function.argtypes = args
    return function


load_resource_image = api("LoadLibraryExW", W.HMODULE, W.LPCWSTR, W.HANDLE, W.DWORD)
free_library = api("FreeLibrary", W.BOOL, W.HMODULE)
enum_languages = api("EnumResourceLanguagesExW", W.BOOL, W.HMODULE, C.c_void_p,
                     C.c_void_p, ENUM_LANGUAGE, C.c_ssize_t, W.DWORD, W.WORD)
find_resource = api("FindResourceExW", W.HANDLE, W.HMODULE, C.c_void_p, C.c_void_p, W.WORD)
resource_size = api("SizeofResource", W.DWORD, W.HMODULE, W.HANDLE)
load_resource = api("LoadResource", W.HANDLE, W.HMODULE, W.HANDLE)
lock_resource = api("LockResource", C.c_void_p, W.HANDLE)
begin_update = api("BeginUpdateResourceW", W.HANDLE, W.LPCWSTR, W.BOOL)
update_resource = api("UpdateResourceW", W.BOOL, W.HANDLE, C.c_void_p,
                      C.c_void_p, W.WORD, C.c_void_p, W.DWORD)
end_update = api("EndUpdateResourceW", W.BOOL, W.HANDLE, W.BOOL)


def manifests(path):
    image = load_resource_image(str(path), None, LOAD_LIBRARY_AS_RESOURCE)
    if not image:
        raise C.WinError(C.get_last_error())
    try:
        languages = []

        @ENUM_LANGUAGE
        def collect(_image, _kind, _name, language, _data):
            languages.append(language)
            return True

        if not enum_languages(image, RT_MANIFEST, DLL_MANIFEST, collect, 0, RESOURCE_ENUM_LN, 0):
            error = C.get_last_error()
            if error in RESOURCE_NOT_FOUND and not languages:
                return []
            raise C.WinError(error)
        result = []
        for language in languages:
            resource = find_resource(image, RT_MANIFEST, DLL_MANIFEST, language)
            if not resource:
                raise C.WinError(C.get_last_error())
            size = resource_size(image, resource)
            if not 1 <= size <= 64 * 1024:
                raise ValueError("invalid DLL manifest size")
            data = load_resource(image, resource)
            address = lock_resource(data) if data else None
            if not address:
                raise C.WinError(C.get_last_error())
            result.append((language, C.string_at(address, size)))
        return result
    finally:
        if not free_library(image):
            raise C.WinError(C.get_last_error())


def desktop_only(raw):
    root = ET.fromstring(raw)
    if root.tag != ASSEMBLY + "assembly" or root.get("manifestVersion") != "1.0":
        return False
    for part in root:
        if part.tag == ASSEMBLY + "dependency":
            assembly = part.find(ASSEMBLY + "dependentAssembly")
            identity = assembly.find(ASSEMBLY + "assemblyIdentity") if assembly is not None else None
            if (identity is None or len(part) != 1 or len(assembly) != 1 or len(identity)
                    or identity.get("name") != "Microsoft.Windows.Common-Controls"
                    or identity.get("version") != "6.0.0.0"
                    or identity.get("publicKeyToken") != "6595b64144ccf1df"
                    or identity.get("type") != "win32"):
                return False
        elif part.tag == TRUST + "trustInfo":
            levels = part.findall(".//" + TRUST + "requestedExecutionLevel")
            if len(levels) != 1 or levels[0].get("level") != "asInvoker" or levels[0].get("uiAccess") != "false":
                return False
            if any(node.tag not in {TRUST + name for name in
                   ("trustInfo", "security", "requestedPrivileges", "requestedExecutionLevel")} for node in part.iter()):
                return False
        elif part.tag == COMPATIBILITY + "compatibility":
            if any(node.tag not in {COMPATIBILITY + name for name in
                   ("compatibility", "application", "supportedOS", "maxversiontested")} for node in part.iter()):
                return False
        elif part.tag == TRUST + "application":
            if any(node.tag not in {TRUST + "windowsSettings", TRUST + "application",
                                   "{http://schemas.microsoft.com/SMI/2016/WindowsSettings}longPathAware"}
                   for node in part.iter()):
                return False
        else:
            return False
    return True


def prepare(root):
    count = 0
    for path in sorted(root.rglob("*")):
        if path.suffix.lower() not in (".dll", ".pyd") or not path.is_file():
            continue
        resources = manifests(path)
        if not resources:
            continue
        if not all(desktop_only(raw) for _, raw in resources):
            raise ValueError(f"unsupported DLL activation manifest for headless provider: {path.name}")
        handle = begin_update(str(path), False)
        if not handle:
            raise C.WinError(C.get_last_error())
        discard = True
        try:
            for language, _ in resources:
                if not update_resource(handle, RT_MANIFEST, DLL_MANIFEST, language, None, 0):
                    raise C.WinError(C.get_last_error())
            discard = False
        finally:
            if not end_update(handle, discard):
                raise C.WinError(C.get_last_error())
        if manifests(path):
            raise ValueError(f"DLL activation manifest still present: {path.name}")
        count += 1
    return count
