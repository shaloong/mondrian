// Owned GPU clip-depth probe. Values are copied through an actual device kernel.
#include "ofxCore.h"
#include "ofxGPURender.h"
#include "ofxImageEffect.h"

#define CL_TARGET_OPENCL_VERSION 120
#include <CL/cl.h>
#ifdef __APPLE__
#import <Metal/Metal.h>
#endif
#include <array>
#include <cstdlib>
#include <cstring>

namespace {
OfxHost* host;
const OfxPropertySuiteV1* props;
const OfxImageEffectSuiteV1* images;

const char* depth(bool half) { return half ? kOfxBitDepthHalf : kOfxBitDepthFloat; }

struct Mode {
  bool halfSource;
  bool halfOutput;
};
Mode mode() {
  const char* value = std::getenv("MONDRIAN_OPENFX_DEVICE_HALF_CASE");
  return {value && std::strncmp(value, "half-", 5) == 0,
          value && std::strstr(value, "-half") != nullptr};
}

struct Image {
  OfxPropertySetHandle handle = nullptr;
  void* data = nullptr;
  std::array<int, 4> bounds{};
  ~Image() { if (handle) { images->clipReleaseImage(handle); } }

  bool fetch(OfxImageEffectHandle effect, const char* name, double frame, bool half) {
    OfxImageClipHandle clip = nullptr;
    char* reportedDepth = nullptr;
    int stride = 0;
    return images->clipGetHandle(effect, name, &clip, nullptr) == kOfxStatOK &&
        images->clipGetImage(clip, frame, nullptr, &handle) == kOfxStatOK &&
        props->propGetPointer(handle, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
        props->propGetString(handle, kOfxImageEffectPropPixelDepth, 0, &reportedDepth) == kOfxStatOK &&
        reportedDepth && std::strcmp(reportedDepth, depth(half)) == 0 &&
        props->propGetIntN(handle, kOfxImagePropBounds, 4, bounds.data()) == kOfxStatOK &&
        props->propGetInt(handle, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK &&
        stride == (bounds[2] - bounds[0]) * (half ? 8 : 16);
  }
};

bool opencl(OfxPropertySetHandle args, const Image& input, const Image& output, Mode format,
            size_t count) {
  void* opaque = nullptr;
  cl_context context = nullptr;
  if (props->propGetPointer(args, kOfxImageEffectPropOpenCLCommandQueue, 0, &opaque) != kOfxStatOK ||
      !opaque) { return false; }
  auto queue = static_cast<cl_command_queue>(opaque);
  if (clGetCommandQueueInfo(queue, CL_QUEUE_CONTEXT, sizeof(context), &context, nullptr) != CL_SUCCESS) {
    return false;
  }
  const char* source = R"(
    kernel void transfer(global const float* source, global float* output, int fromHalf, int toHalf) {
      size_t i = get_global_id(0);
      float4 value = fromHalf ? vload_half4(i, (global const half*)source) : vload4(i, source);
      if (toHalf) vstore_half4_rte(value, i, (global half*)output);
      else vstore4(value, i, output);
    })";
  cl_int status = CL_SUCCESS;
  cl_program program = clCreateProgramWithSource(context, 1, &source, nullptr, &status);
  if (!program || status != CL_SUCCESS) { return false; }
  cl_kernel kernel = nullptr;
  if (clBuildProgram(program, 0, nullptr, "-cl-std=CL1.2", nullptr, nullptr) == CL_SUCCESS) {
    kernel = clCreateKernel(program, "transfer", &status);
  }
  cl_mem src = static_cast<cl_mem>(input.data);
  cl_mem dst = static_cast<cl_mem>(output.data);
  cl_int fromHalf = format.halfSource, toHalf = format.halfOutput;
  const bool submitted = kernel && status == CL_SUCCESS &&
      clSetKernelArg(kernel, 0, sizeof(src), &src) == CL_SUCCESS &&
      clSetKernelArg(kernel, 1, sizeof(dst), &dst) == CL_SUCCESS &&
      clSetKernelArg(kernel, 2, sizeof(fromHalf), &fromHalf) == CL_SUCCESS &&
      clSetKernelArg(kernel, 3, sizeof(toHalf), &toHalf) == CL_SUCCESS &&
      clEnqueueNDRangeKernel(queue, kernel, 1, nullptr, &count, nullptr, 0, nullptr, nullptr) == CL_SUCCESS;
  if (kernel) { clReleaseKernel(kernel); }
  clReleaseProgram(program);
  return submitted;
}

#ifdef __APPLE__
bool metal(OfxPropertySetHandle args, const Image& input, const Image& output, Mode format,
           size_t count) {
  void* opaque = nullptr;
  if (props->propGetPointer(args, kOfxImageEffectPropMetalCommandQueue, 0, &opaque) != kOfxStatOK ||
      !opaque) { return false; }
  id<MTLCommandQueue> queue = (__bridge id<MTLCommandQueue>)opaque;
  NSString* code = @"#include <metal_stdlib>\nusing namespace metal;\n"
      @"kernel void depth_transfer(device const float4* src [[buffer(0)]], device float4* dst [[buffer(1)]],"
      @"constant uint2& mode [[buffer(2)]], uint i [[thread_position_in_grid]]) {"
      @"float4 value = mode.x ? float4(((device const half4*)src)[i]) : src[i];"
      @"if (mode.y) ((device half4*)dst)[i] = half4(value); else dst[i] = value; }";
  id<MTLLibrary> library = [queue.device newLibraryWithSource:code options:nil error:nullptr];
  id<MTLFunction> function = [library newFunctionWithName:@"depth_transfer"];
  if (!function) { return false; }
  id<MTLComputePipelineState> pipeline =
      [queue.device newComputePipelineStateWithFunction:function error:nullptr];
  if (!pipeline) { return false; }
  id<MTLCommandBuffer> command = [queue commandBuffer];
  id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
  if (!encoder) { return false; }
  const uint32_t depths[]{format.halfSource, format.halfOutput};
  [encoder setComputePipelineState:pipeline];
  [encoder setBuffer:(__bridge id<MTLBuffer>)input.data offset:0 atIndex:0];
  [encoder setBuffer:(__bridge id<MTLBuffer>)output.data offset:0 atIndex:1];
  [encoder setBytes:depths length:sizeof(depths) atIndex:2];
  [encoder dispatchThreads:MTLSizeMake(count, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
  [encoder endEncoding];
  [command commit];
  return true;
}
#endif

OfxStatus entry(const char* action, const void* instance, OfxPropertySetHandle in,
                OfxPropertySetHandle out) {
  auto effect = reinterpret_cast<OfxImageEffectHandle>(const_cast<void*>(instance));
  if (std::strcmp(action, kOfxActionLoad) == 0) {
    props = static_cast<const OfxPropertySuiteV1*>(host->fetchSuite(host->host, kOfxPropertySuite, 1));
    images = static_cast<const OfxImageEffectSuiteV1*>(host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
    return props && images ? kOfxStatOK : kOfxStatFailed;
  }
  if (std::strcmp(action, kOfxActionDescribe) == 0) {
    OfxPropertySetHandle p = nullptr;
    if (images->getPropertySet(effect, &p) != kOfxStatOK) { return kOfxStatFailed; }
    props->propSetString(p, kOfxPropLabel, 0, "Device Depth Probe");
    props->propSetString(p, kOfxImageEffectPropSupportedContexts, 0, kOfxImageEffectContextFilter);
    props->propSetString(p, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthFloat);
    props->propSetString(p, kOfxImageEffectPropSupportedPixelDepths, 1, kOfxBitDepthHalf);
    props->propSetInt(p, kOfxImageEffectPropSupportsMultipleClipDepths, 0, 1);
    props->propSetString(p, kOfxImageEffectPropOpenCLRenderSupported, 0, "true");
#ifdef __APPLE__
    props->propSetString(p, kOfxImageEffectPropMetalRenderSupported, 0, "true");
#endif
    return kOfxStatOK;
  }
  if (std::strcmp(action, kOfxImageEffectActionDescribeInContext) == 0) {
    for (const char* name : {kOfxImageEffectSimpleSourceClipName, kOfxImageEffectOutputClipName}) {
      OfxPropertySetHandle clip = nullptr;
      if (images->clipDefine(effect, name, &clip) != kOfxStatOK ||
          props->propSetString(clip, kOfxImageEffectPropSupportedComponents, 0,
                               kOfxImageComponentRGBA) != kOfxStatOK) { return kOfxStatFailed; }
    }
    return kOfxStatOK;
  }
  const auto format = mode();
  if (std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0) {
    return props->propSetString(out, "OfxImageClipPropDepth_Source", 0, depth(format.halfSource)) == kOfxStatOK &&
        props->propSetString(out, "OfxImageClipPropDepth_Output", 0, depth(format.halfOutput)) == kOfxStatOK &&
        props->propSetString(out, kOfxImageEffectPropPreMultiplication, 0,
                             kOfxImageUnPreMultiplied) == kOfxStatOK ? kOfxStatOK : kOfxStatFailed;
  }
  if (std::strcmp(action, kOfxImageEffectActionRender) == 0) {
    Image input, output;
    double frame = 0;
    if (props->propGetDouble(in, kOfxPropTime, 0, &frame) != kOfxStatOK ||
        !input.fetch(effect, kOfxImageEffectSimpleSourceClipName, frame, format.halfSource) ||
        !output.fetch(effect, kOfxImageEffectOutputClipName, frame, format.halfOutput) ||
        input.bounds != output.bounds) { return kOfxStatFailed; }
    const size_t count = size_t(output.bounds[2] - output.bounds[0]) *
                         size_t(output.bounds[3] - output.bounds[1]);
#ifdef __APPLE__
    int enabled = 0;
    if (props->propGetInt(in, kOfxImageEffectPropMetalEnabled, 0, &enabled) == kOfxStatOK && enabled) {
      return metal(in, input, output, format, count) ? kOfxStatOK : kOfxStatFailed;
    }
#endif
    return opencl(in, input, output, format, count) ? kOfxStatOK : kOfxStatFailed;
  }
  return kOfxStatReplyDefault;
}
void setHost(OfxHost* value) { host = value; }
OfxPlugin plugin{kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.device-depth", 1, 0, setHost, entry};
}

extern "C" {
OfxExport int OfxGetNumberOfPlugins(void) { return 1; }
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index == 0 ? &plugin : nullptr; }
}
