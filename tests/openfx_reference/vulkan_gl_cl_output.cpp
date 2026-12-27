// SPDX-License-Identifier: BSD-3-Clause
// Hardware qualification of Vulkan external memory through GL/CL interop.
#include "vulkan_output_qualification.h"

#ifdef _WIN32
#include <GL/gl.h>
#else
#include <GL/glx.h>
#endif
#ifndef APIENTRY
#define APIENTRY
#endif
#include <cstdint>
#define CL_TARGET_OPENCL_VERSION 120
#include <CL/cl.h>

extern "C" {
CL_API_ENTRY cl_mem CL_API_CALL clCreateFromGLBuffer(cl_context,cl_mem_flags,cl_uint,cl_int*);
CL_API_ENTRY cl_int CL_API_CALL clEnqueueAcquireGLObjects(cl_command_queue,cl_uint,const cl_mem*,cl_uint,const cl_event*,cl_event*);
CL_API_ENTRY cl_int CL_API_CALL clEnqueueReleaseGLObjects(cl_command_queue,cl_uint,const cl_mem*,cl_uint,const cl_event*,cl_event*);
}


namespace {
using namespace MondrianVulkanTest;

struct GlContext {
#ifdef _WIN32
  HWND window = nullptr;
  HDC display = nullptr;
  HGLRC context = nullptr;
  GlContext() {
    window = CreateWindowExW(0,L"STATIC",L"",WS_POPUP,0,0,1,1,nullptr,nullptr,GetModuleHandleW(nullptr),nullptr);
    require(window != nullptr,"create hidden window");
    display = GetDC(window);
    require(display != nullptr,"open window DC");
    PIXELFORMATDESCRIPTOR format{};
    format.nSize=sizeof(format); format.nVersion=1;
    format.dwFlags=PFD_DRAW_TO_WINDOW|PFD_SUPPORT_OPENGL; format.iPixelType=PFD_TYPE_RGBA; format.cColorBits=32;
    const int i=ChoosePixelFormat(display,&format);
    require(i && SetPixelFormat(display,i,&format),"choose WGL format");
    context=wglCreateContext(display);
    require(context && wglMakeCurrent(display,context),"make WGL current");
  }
  ~GlContext() {
    wglMakeCurrent(nullptr,nullptr);
    if(context)wglDeleteContext(context);
    if(display)ReleaseDC(window,display);
    if(window)DestroyWindow(window);
  }
  static auto address(const char* name) { return wglGetProcAddress(name); }
  static constexpr cl_context_properties clDisplay=0x200b;
#else
  Display* display=nullptr;
  GLXContext context=nullptr;
  GLXPbuffer pbuffer=0;
  GlContext() {
    display=XOpenDisplay(nullptr);
    require(display != nullptr,"connect to X11");
    const int attr[]{GLX_DRAWABLE_TYPE, GLX_PBUFFER_BIT, GLX_RENDER_TYPE, GLX_RGBA_BIT, None};
    int count=0;
    auto configs=glXChooseFBConfig(display,DefaultScreen(display),attr,&count);
    require(configs && count,"choose GLX config");
    auto config=configs[0];
    XFree(configs);
    context=glXCreateNewContext(display,config,GLX_RGBA_TYPE,nullptr,True);
    const int size[]{GLX_PBUFFER_WIDTH,1,GLX_PBUFFER_HEIGHT,1,None};
    pbuffer=glXCreatePbuffer(display,config,size);
    require(context && pbuffer && glXMakeContextCurrent(display,pbuffer,pbuffer,context),"make GLX current");
  }
  ~GlContext() {
    glXMakeContextCurrent(display,None,None,nullptr);
    if(pbuffer)glXDestroyPbuffer(display,pbuffer);
    if(context)glXDestroyContext(display,context);
    if(display)XCloseDisplay(display);
  }
  static auto address(const char* name) { return glXGetProcAddressARB(reinterpret_cast<const GLubyte*>(name)); }
  static constexpr cl_context_properties clDisplay=0x200a;
#endif
  template<class T> static T load(const char* name) {
    auto call=reinterpret_cast<T>(address(name));
    require(call != nullptr,name);
    return call;
  }
};
void glCheck(const char* what) {
  if (auto code=glGetError(); code != GL_NO_ERROR) {
    std::fprintf(stderr,"GL %#x at %s\n",code,what);
    throw std::runtime_error(what);
  }
}
void clCheck(cl_int result,const char* what) {
  if (result != CL_SUCCESS) {
    std::fprintf(stderr,"CL %d at %s\n",result,what);
    throw std::runtime_error(what);
  }
}
struct SharedObjects {
  GLuint memory=0,semaphore=0,buffer=0,stage=0;
  cl_context clContext=nullptr;
  cl_command_queue clQueue=nullptr;
  cl_mem clBuffer=nullptr;
  ~SharedObjects() {
    if(clQueue) clFinish(clQueue);
    if(clBuffer) clReleaseMemObject(clBuffer);
    if(clQueue) clReleaseCommandQueue(clQueue);
    if(clContext) clReleaseContext(clContext);
    const auto deleteBuffers=GlContext::load<void(APIENTRY*)(GLsizei,const GLuint*)>("glDeleteBuffers");
    if(stage)deleteBuffers(1,&stage);
    if(buffer)deleteBuffers(1,&buffer);
    if(semaphore)GlContext::load<void(APIENTRY*)(GLsizei,const GLuint*)>("glDeleteSemaphoresEXT")(1,&semaphore);
    if(memory)GlContext::load<void(APIENTRY*)(GLsizei,const GLuint*)>("glDeleteMemoryObjectsEXT")(1,&memory);
  }
};
void roundTrip(bool requireDirect) {
  GlContext gl;
  using Uuid=std::array<unsigned char,16>;
  Uuid device{}, driver{};
  GlContext::load<void(APIENTRY*)(GLenum,GLuint,GLubyte*)>("glGetUnsignedBytei_vEXT")(0x9597,0,device.data());
  GlContext::load<void(APIENTRY*)(GLenum,GLubyte*)>("glGetUnsignedBytevEXT")(0x9598,driver.data());
  glCheck("query GL UUIDs");
  require(driver != Uuid{} && device != Uuid{},"nonzero GL identities");
  std::printf("GPU: %s\n",glGetString(GL_RENDERER));
  const std::array<OfxRGBAColourF, 3> pixels{{
      {-2.5f, 5.f, .25f, .5f}, {.125f, -4.f, 9.f, .75f}, {8.f, .25f, -1.f, .125f},
  }};
  constexpr unsigned width = 17, height = 5;
  Target vk;
  vk.prepare(width*height*sizeof(pixels.front()),device.data(),driver.data());

  SharedObjects data;
  const auto loadGen=[](const char* name){return GlContext::load<void(APIENTRY*)(GLsizei,GLuint*)>(name);};
  loadGen("glCreateMemoryObjectsEXT")(1,&data.memory);
  const GLint dedicated=GL_TRUE;
  GlContext::load<void(APIENTRY*)(GLuint,GLenum,const GLint*)>("glMemoryObjectParameterivEXT")(
      data.memory,0x9581,&dedicated);
  loadGen("glGenSemaphoresEXT")(1,&data.semaphore);
#ifdef _WIN32
  GlContext::load<void(APIENTRY*)(GLuint,uint64_t,GLenum,void*)>("glImportMemoryWin32HandleEXT")(
      data.memory,vk.loan.allocation_bytes,0x9587,reinterpret_cast<void*>(vk.loan.memory));
  glCheck("import GL memory NT handle");
  GlContext::load<void(APIENTRY*)(GLuint,GLenum,void*)>("glImportSemaphoreWin32HandleEXT")(
      data.semaphore,0x9587,reinterpret_cast<void*>(vk.loan.semaphore));
  glCheck("import GL semaphore NT handle");
#else
  GlContext::load<void(APIENTRY*)(GLuint,uint64_t,GLenum,int)>("glImportMemoryFdEXT")(
      data.memory,vk.loan.allocation_bytes,0x9586,static_cast<int>(vk.loan.memory));
  glCheck("import GL memory FD"); vk.ownMemory=false;
  GlContext::load<void(APIENTRY*)(GLuint,GLenum,int)>("glImportSemaphoreFdEXT")(
      data.semaphore,0x9586,static_cast<int>(vk.loan.semaphore));
  glCheck("import GL semaphore FD"); vk.ownSemaphore=false;
#endif
  loadGen("glCreateBuffers")(1,&data.buffer);
  GlContext::load<void(APIENTRY*)(GLuint,std::intptr_t,GLuint,uint64_t)>("glNamedBufferStorageMemEXT")(
      data.buffer,vk.bytes,data.memory,0);
  glCheck("bind Vulkan-backed GL buffer");
  using GlSem=void(APIENTRY*)(GLuint,GLuint,const GLuint*,GLuint,const GLuint*,const GLenum*);
  const auto wait = GlContext::load<GlSem>("glWaitSemaphoreEXT");
  const auto signal = GlContext::load<GlSem>("glSignalSemaphoreEXT");
  const auto waitForVulkan = [&] {
    wait(data.semaphore,1,&data.buffer,0,nullptr,nullptr);
    glFinish();
    glCheck("wait for Vulkan release in GL");
  };
  waitForVulkan();

  cl_uint platformCount=0;
  clCheck(clGetPlatformIDs(0,nullptr,&platformCount),"count CL platforms");
  std::vector<cl_platform_id> platforms(platformCount);
  clCheck(clGetPlatformIDs(platformCount,platforms.data(),nullptr),"read CL platforms");
  cl_device_id clDevice=nullptr;
  cl_context_properties attributes[]{CL_CONTEXT_PLATFORM,0,0x2008,
      reinterpret_cast<cl_context_properties>(gl.context),GlContext::clDisplay,
      reinterpret_cast<cl_context_properties>(gl.display),0};
  using Query=cl_int(CL_API_CALL*)(const cl_context_properties*,cl_uint,size_t,void*,size_t*);
  for(auto platform:platforms) {
    auto f=reinterpret_cast<Query>(clGetExtensionFunctionAddressForPlatform(platform,"clGetGLContextInfoKHR"));
    if(!f)continue;
    attributes[1]=reinterpret_cast<cl_context_properties>(platform);
    if(f(attributes,0x2006,sizeof(clDevice),&clDevice,nullptr)==CL_SUCCESS && clDevice)break;
    clDevice=nullptr;
  }
  require(clDevice != nullptr,"match OpenCL device using the GL share context");
  cl_int code=0;
  data.clContext=clCreateContext(attributes,1,&clDevice,nullptr,nullptr,&code);
  clCheck(code,"create shared CL context");
  data.clQueue=clCreateCommandQueue(data.clContext,clDevice,0,&code);
  clCheck(code,"create shared CL queue");
  data.clBuffer=clCreateFromGLBuffer(data.clContext,CL_MEM_READ_WRITE,data.buffer,&code);

  if (code == CL_INVALID_GL_OBJECT && !data.clBuffer && !requireDirect) {
    std::puts("OpenCL declined the external GL buffer; testing one GPU copy from a shared GL buffer");
    loadGen("glCreateBuffers")(1,&data.stage);
    GlContext::load<void(APIENTRY*)(GLuint,std::intptr_t,const void*,GLbitfield)>("glNamedBufferStorage")(
        data.stage,vk.bytes,nullptr,0);
    glFinish();
    glCheck("allocate ordinary immutable GL buffer");
    data.clBuffer=clCreateFromGLBuffer(data.clContext,CL_MEM_READ_WRITE,data.stage,&code);
  }
  clCheck(code,"create an OpenCL buffer for the selected route");
  require(data.clBuffer != nullptr,"create non-null CL buffer");
  for (size_t frame=0; frame<pixels.size(); ++frame) {
    if (frame != 0) {
      vk.submit(vk.family,true);
      waitForVulkan();
    }

    const auto& pixel=pixels[frame];
    clCheck(clEnqueueAcquireGLObjects(data.clQueue,1,&data.clBuffer,0,nullptr,nullptr),
        "acquire GL buffer in CL");
    clCheck(clEnqueueFillBuffer(data.clQueue,data.clBuffer,&pixel,sizeof(pixel),0,vk.bytes,0,nullptr,nullptr),
        "write packed HDR RGBA32F pixels in OpenCL");
    clCheck(clEnqueueReleaseGLObjects(data.clQueue,1,&data.clBuffer,0,nullptr,nullptr),
        "release shared CL buffer");
    clCheck(clFinish(data.clQueue),"complete OpenCL write and release");
    if (data.stage) {
      GlContext::load<void(APIENTRY*)(GLuint,GLuint,std::intptr_t,std::intptr_t,std::intptr_t)>("glCopyNamedBufferSubData")(
          data.stage,data.buffer,0,0,vk.bytes);
      glCheck("copy GL/CL storage on the GPU");
    }
    signal(data.semaphore,1,&data.buffer,0,nullptr,nullptr);
    glFinish();
    glCheck("signal Vulkan from GL");
    vk.submit(vk.family,false);

    void* mapped=nullptr;
    check(vkMapMemory(vk.device,vk.readback.memory,0,vk.bytes,0,&mapped),"map Vulkan test readback");
    bool bits = true;
    for (size_t i=0; i<vk.bytes/sizeof(pixel); ++i) {
      bits = bits && !std::memcmp(static_cast<const char*>(mapped)+i*sizeof(pixel),&pixel,sizeof(pixel));
    }
    vkUnmapMemory(vk.device,vk.readback.memory);
    require(bits,"Vulkan read back exact CL-written RGBA32F bits");
  }
  std::printf("%s: %zu frames, %u HDR RGBA32F pixels per frame matched bit for bit\n",
      data.stage ? "Shared GL buffer and one GPU copy" : "Same allocation across all APIs",
      pixels.size(), width*height);
}
}

int main(int argc, char** argv) {
  try {
    const bool requireDirect = argc == 2 && std::strcmp(argv[1],"--require-direct") == 0;
    require(argc == 1 || requireDirect,"optional argument: --require-direct");
    roundTrip(requireDirect);
    return 0;
  } catch(const std::exception& e) {
    std::fprintf(stderr,"%s\n",e.what());
    return 1;
  }
}
