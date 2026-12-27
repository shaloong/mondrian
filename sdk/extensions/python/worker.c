/* Optional CPython runtime. The operating-system native container is
 * already active at entry. Python's configuration selects only the
 * verified payload's interpreter resources and per-provider environment. */
#include <Python.h>
#include <stdlib.h>
#include <wchar.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#endif

#if PY_VERSION_HEX < 0x030C0000
#error "CPython 3.12 or later is required"
#endif

static wchar_t *join(const wchar_t *root,const wchar_t *leaf) {
    size_t a=wcslen(root), b=wcslen(leaf);
    wchar_t *path=(wchar_t *)malloc((a+b+2)*sizeof(wchar_t));
    if(!path)return NULL;
    wmemcpy(path,root,a);
#ifdef _WIN32
    path[a]=L'\\';
#else
    path[a]=L'/';
#endif
    wmemcpy(path+a+1,leaf,b+1);
    return path;
}

static PyStatus append_path(PyConfig *config,const wchar_t *root,const wchar_t *leaf){
    wchar_t *full=join(root,leaf);
    if(!full)return PyStatus_NoMemory();
    PyStatus status=PyWideStringList_Append(&config->module_search_paths,full);
    free(full);
    return status;
}

static int run(const wchar_t *executable) {
    wchar_t *root=(wchar_t *)malloc((wcslen(executable)+1)*sizeof(wchar_t));
    if(!root)return 1;
    wcscpy(root,executable);
#ifdef _WIN32
    wchar_t *separator=wcsrchr(root,L'\\');
    const wchar_t *dynload=L"DLLs";
#else
    wchar_t *separator=wcsrchr(root,L'/');
    wchar_t dynload[80];
    if(swprintf(dynload,80,L"lib/python%d.%d/lib-dynload",PY_MAJOR_VERSION,PY_MINOR_VERSION)<0){
        free(root);return 1;
    }
#endif
    if(!separator || separator==root){free(root);return 1;}
    *separator=0;
    PyConfig config;
    PyConfig_InitIsolatedConfig(&config);
    config.parse_argv=0;
    config.site_import=0;
    config.user_site_directory=0;
    config.write_bytecode=0;
    config.configure_c_stdio=1;
    config.module_search_paths_set=1;
    // Fill all path outputs to avoid searching a system Python installation.
    wchar_t **home[]={&config.home,&config.prefix,&config.exec_prefix,&config.base_prefix,&config.base_exec_prefix};
    wchar_t **exe[]={&config.program_name,&config.executable,&config.base_executable};
    PyStatus status=PyStatus_Ok();
    for(size_t i=0;i<sizeof(home)/sizeof(home[0]);++i){
        status=PyConfig_SetString(&config,home[i],root);
        if(PyStatus_Exception(status))goto done;
    }
    for(size_t i=0;i<sizeof(exe)/sizeof(exe[0]);++i){
        status=PyConfig_SetString(&config,exe[i],executable);
        if(PyStatus_Exception(status))goto done;
    }
    const wchar_t *paths[]={L"stdlib.zip",dynload,L"site-packages"};
    for(size_t i=0;i<sizeof(paths)/sizeof(paths[0]);++i){
        status=append_path(&config,root,paths[i]);
        if(PyStatus_Exception(status))goto done;
    }
    wchar_t *bootstrap=join(root,L"provider.py");
    if(!bootstrap){status=PyStatus_NoMemory();goto done;}
    status=PyConfig_SetString(&config,&config.run_filename,bootstrap);
    free(bootstrap);
    if(PyStatus_Exception(status))goto done;
    status=Py_InitializeFromConfig(&config);
done:
    PyConfig_Clear(&config);
    free(root);
    if(PyStatus_Exception(status))return 1;
    return Py_RunMain();
}

static int preinitialize(void) {
    PyPreConfig config;
    PyPreConfig_InitIsolatedConfig(&config);
    config.utf8_mode=1;
    return !PyStatus_Exception(Py_PreInitialize(&config));
}

#ifdef _WIN32
int WINAPI wWinMain(HINSTANCE h,HINSTANCE previous,PWSTR command,int show){
    (void)h;(void)previous;(void)command;(void)show;
    wchar_t executable[32768];
    DWORD n=GetModuleFileNameW(NULL,executable,32768);
    if(!n||n>=32768||!preinitialize())return 1;
    return run(executable);
}
#else
int main(int argc,char **argv){
    if(argc!=1||argv[0][0]!='/'||!preinitialize())return 1;
    wchar_t *executable=Py_DecodeLocale(argv[0],NULL);
    if(!executable)return 1;
    int status=run(executable);
    PyMem_RawFree(executable);
    return status;
}
#endif
