// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Native temporal/source-delivery fixture. Keep the independent pixel,
// concurrent lease, cancellation and ownership oracles when extending it.
#include "ofxCore.h"
#include "ofxImageEffect.h"
#include "ofxProperty.h"
#include "ofxPixels.h"
#include <array>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <thread>
#include <limits>
#include <utility>
#include <cmath>
#include <stdexcept>

namespace {
OfxHost* host = nullptr;
const OfxPropertySuiteV1* property = nullptr;
const OfxImageEffectSuiteV1* image = nullptr;
void setHost(OfxHost* value) { host = value; }
bool log(const char* action) {
  // Optional bounded-run diagnostic, independent of a test's RAII log. Keep
  // only the current failed run; its timestamps distinguish source waits from
  // repeated native executions without changing any action or timeout.
  if (const char* diagnostic = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_DIAG_LOG")) {
    FILE* trace = std::fopen(diagnostic, "ab");
    if (!trace) { return false; }
    const auto now = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now().time_since_epoch()).count();
    const bool written = std::fprintf(trace, "%lld %s\n", static_cast<long long>(now), action) > 0;
    if (std::fclose(trace) != 0 || !written) { return false; }
  }
  const char* path = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG");
  if (!path) { return false; }
  FILE* file = std::fopen(path, "ab");
  if (!file) { return false; }
  const bool ok = std::fprintf(file, "%s\n", action) > 0;
  return std::fclose(file) == 0 && ok;
}
// Independent fixture declarations. All modes keep the same physical pixels;
// canonical geometry/requests deliberately vary with the declared sampling.
struct SamplingOracle {
  double par;
  OfxPointD scale;
  std::array<std::array<double,4>,2> sourceRods;
  OfxRectD outputRod, a, b, future, subset;
  int aRight;
};
SamplingOracle samplingOracle() {
  const char* mode = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_SAMPLING");
  if (mode && !std::strcmp(mode,"fractional")) {
    return {1,{1,1},{{{-1.875,3.125,-.125,5.875},{4.125,-2.875,7.875,-2.125}}},
            {-1,-1,4,3}, {-100,2,-1,5}, {-1,4,0,6}, {5,-3,7,-2}, {-2,4,-1,5}, -1};
  }
  if (mode && !std::strcmp(mode,"par")) {
    return {1.5,{0.5,2.0/3.0},{{{-6,4.5,0,9},{12,-4.5,24,-3}}},
            {-3,-1.5,12,4.5}, {-100,4.625,-3.125,7.375}, {-3,6,0,9},
            {15,-4.5,21,-3}, {-6,6,-3,7.5}, -1};
  }
  if (mode && !std::strcmp(mode,"adjacent")) {
    return {1,{3,1},{{{-2.0/3.0,3,0,6},{4.0/3.0,-3,8.0/3.0,-2}}},
            {-1.0/3.0,-1,4.0/3.0,3},
            {-100,2,std::nextafter(-1.0/3.0,std::numeric_limits<double>::infinity()),5},
            {-0.25,4,0,6}, {1.75,-3,2.25,-2}, {-0.625,4,-0.375,5}, 0};
  }
  if (mode) { throw std::invalid_argument("unknown source-delivery sampling fixture"); }
  return {1,{1,1},{{{-2,3,0,6},{4,-3,8,-2}}},
          {-1,-1,4,3}, {-100,2,-1,5}, {-1,4,0,6}, {5,-3,7,-2}, {-2,4,-1,5}, -1};
}
bool producerMode() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_PRODUCER");
  return mode && !std::strcmp(mode, "1");
}
std::array<double,4> producerRod(double time) {
  if (time < 1) { return {-2,-2,10,4}; }
  if (time < 3) { return {.125,1e-300,1.875,1e-200}; }
  return {.5,.5,.5,1.5};
}
bool producerGeometry(OfxImageClipHandle clip, double time) {
  OfxRectD rod{};
  return image->clipGetRegionOfDefinition(clip,time,&rod)==kOfxStatOK &&
      std::array<double,4>{rod.x1,rod.y1,rod.x2,rod.y2}==producerRod(time);
}
struct Image {
  OfxPropertySetHandle value = nullptr;
  ~Image() { if (value) { image->clipReleaseImage(value); } }
  OfxRGBAColourF* data = nullptr;
  int row = 0;
  std::array<int, 4> bounds{};
  std::array<int, 4> rod{};
  bool fetch(OfxImageClipHandle clip, double time, std::array<int, 4> expected,
             const OfxRectD* region = nullptr, int storedWidth = 0,
             const std::array<int,4>* expectedRod = nullptr) {
    // Independent fixture storage declarations: fringe pixels stay outside
    // exposed support, but every view keeps the physical backing stride.
    int physicalWidth = storedWidth ? storedWidth : expected[2] - expected[0];
    const char* bordered = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_BORDERED");
    if (bordered && !std::strcmp(bordered, "1")) {
      if (time == -1.5) { physicalWidth = 4; }
      else if (time == 2.25) { physicalWidth = 6; }
    }
    double par = 0;
    void* pointer = nullptr;
    const bool fetched =
      image->clipGetImage(clip, time, region, &value) == kOfxStatOK && value &&
      property->propGetPointer(value, kOfxImagePropData, 0, &pointer) == kOfxStatOK && pointer;
    data = static_cast<OfxRGBAColourF*>(pointer);
    return fetched &&
      property->propGetInt(value, kOfxImagePropRowBytes, 0, &row) == kOfxStatOK &&
      property->propGetIntN(value, kOfxImagePropBounds, 4, bounds.data()) == kOfxStatOK && bounds == expected &&
      property->propGetIntN(value, kOfxImagePropRegionOfDefinition, 4, rod.data()) == kOfxStatOK &&
      (expectedRod ? rod == *expectedRod : region || rod == expected) &&
      property->propGetDouble(value, kOfxImagePropPixelAspectRatio, 0, &par) == kOfxStatOK && par == samplingOracle().par &&
      row == -physicalWidth * int(sizeof(OfxRGBAColourF));
  }
  OfxRGBAColourF& pixel(int topDownIndex) {
    const int width = bounds[2] - bounds[0], height = bounds[3] - bounds[1];
    // Host supplies bottom-origin bounds/data and a negative row stride.
    auto* rowData = reinterpret_cast<OfxRGBAColourF*>(reinterpret_cast<char*>(data) +
        (height - 1 - topDownIndex / width) * row);
    return rowData[topDownIndex % width];
  }
  OfxRGBAColourF& at(int x, int y) {
    return reinterpret_cast<OfxRGBAColourF*>(reinterpret_cast<char*>(data) + (y - bounds[1])*row)[x - bounds[0]];
  }
};
struct Instance {
  bool dependenciesPrepared = false;
  double time = 0;
  unsigned renders = 0;
};
bool emptySourceRod(OfxImageClipHandle source) {
  OfxRectD rod{};
  if (image->clipGetRegionOfDefinition(source, 4.5, &rod) != kOfxStatOK) { return false; }
  if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_ABSENT")) {
    return rod.x1 == 0 && rod.y1 == 0 && rod.x2 == 0 && rod.y2 == 0;
  }
  return rod.x1 == 7 && rod.y1 == -5 && rod.x2 == 7 && rod.y2 == -3;
}
bool sourceRods(OfxImageClipHandle source) {
  const auto oracle = samplingOracle();
  const std::array<double,2> times{-1.5,2.25};
  for (size_t i=0; i<times.size(); ++i) {
    OfxRectD rod{};
    if (image->clipGetRegionOfDefinition(source, times[i], &rod) != kOfxStatOK ||
        std::array<double, 4>{rod.x1, rod.y1, rod.x2, rod.y2} != oracle.sourceRods[i]) { return false; }
  }
  return true;
}
bool renderRegions(OfxImageClipHandle source, Image& current, Image& result, bool fullAfter) {
  const auto oracle = samplingOracle();
  const auto demandA=oracle.a, demandB=oracle.b, demandF=oracle.future;
  const std::array<int,4> boundsA{-2,3,oracle.aRight,5};
  const std::array<int,4> pastRod{-2,3,0,6};
  const bool declaredRoi = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_DECLARED_ROI") != nullptr;
  const auto* requestA = declaredRoi ? nullptr : &demandA;
  Image a, b, f, again, sub;
  if (!a.fetch(source,-1.5,boundsA,requestA,0,&pastRod) ||
      !b.fetch(source,-1.5,{-1,4,0,6},&demandB) ||
      !f.fetch(source,2.25,{5,-3,7,-2},&demandF) ||
      a.rod != std::array<int,4>{-2,3,0,6} || b.rod != a.rod ||
      f.rod != std::array<int,4>{4,-3,8,-2} ||
      !again.fetch(source,-1.5,boundsA,requestA,0,&pastRod) || again.data != a.data) { return false; }
  const auto subset=oracle.subset;
  if (!sub.fetch(source,-1.5,{-2,4,-1,5},&subset,oracle.aRight+2) || sub.rod != a.rod ||
      &sub.at(-2,4) != &a.at(-2,4)) { return false; }
  char *idA=nullptr, *idB=nullptr, *idSub=nullptr;
  if (property->propGetString(a.value,kOfxImagePropUniqueIdentifier,0,&idA) != kOfxStatOK ||
      property->propGetString(b.value,kOfxImagePropUniqueIdentifier,0,&idB) != kOfxStatOK ||
      property->propGetString(sub.value,kOfxImagePropUniqueIdentifier,0,&idSub) != kOfxStatOK ||
      !idA || !idB || !idSub || std::strcmp(idA,idB) || std::strcmp(idA,idSub)) { return false; }
  const OfxRectD outside{50,50,51,51};
  OfxPropertySetHandle absent=nullptr;
  if (image->clipGetImage(source,-1.5,&outside,&absent) != kOfxStatFailed || absent) {
    if (absent) { image->clipReleaseImage(absent); }
    return false;
  }
  std::atomic<bool> valid{true};
  std::array<std::thread,8> readers;
  for (auto& reader:readers) {
    reader=std::thread([&] {
      Image x,y,z;
      if (!x.fetch(source,-1.5,boundsA,requestA,0,&pastRod) || x.data!=a.data ||
          !y.fetch(source,-1.5,{-1,4,0,6},&demandB) || y.data!=b.data ||
          !z.fetch(source,2.25,{5,-3,7,-2},&demandF) || z.data!=f.data) { valid.store(false); }
    });
  }
  for (auto& reader:readers) { reader.join(); }
  if (!valid.load() || !sourceRods(source) || !log("regional-sources-held")) { return false; }
  Image full, after;
  if (fullAfter) {
    char* fullId=nullptr;
    const auto& rod=oracle.sourceRods[0];
    const OfxRectD fullDemand{rod[0],rod[1],rod[2],rod[3]};
    if (!full.fetch(source,-1.5,{-2,3,0,6},declaredRoi ? &fullDemand : nullptr) ||
        property->propGetString(full.value,kOfxImagePropUniqueIdentifier,0,&fullId) != kOfxStatOK ||
        !fullId || std::strcmp(fullId,idA) ||
        !after.fetch(source,-1.5,boundsA,requestA,0,&pastRod) || after.data!=a.data) {return false;}
    for (int y=3;y<5;++y) for (int x=-2;x<oracle.aRight;++x) {
      if (std::memcmp(&a.at(x,y),&full.at(x,y),sizeof(OfxRGBAColourF))) {return false;}
    }
    for (int y=4;y<6;++y) {
      if (std::memcmp(&b.at(-1,y),&full.at(-1,y),sizeof(OfxRGBAColourF))) {return false;}
    }
    if (!log("full-after-regions-held")) {return false;}
  }
  for (int i=0;i<6;++i) {
    const auto& c=current.pixel(i);
    const int row=(i/2)%2;
    const auto& p=i%2 ? b.at(-1,5-row) : a.at(-2,4-row);
    const auto& q=f.pixel(i%2);
    result.at(i%3,1-i/3)={c.r+2*p.r+3*q.r,c.g+2*p.g+3*q.g,c.b+2*p.b+3*q.b,c.a+2*p.a+3*q.a};
  }
  return true;
}
// A generic source-copy mode for producer-owned crops. The Rust qualification
// compares its complete output with independently rasterized title pixels; this
// plugin checks native RoD, bounds, stride and image-lease consistency only.
bool fetchTitleImage(Image& target, OfxImageClipHandle clip, double time) {
  void* pointer = nullptr;
  if (image->clipGetImage(clip,time,nullptr,&target.value) != kOfxStatOK || !target.value ||
      property->propGetPointer(target.value,kOfxImagePropData,0,&pointer) != kOfxStatOK || !pointer ||
      property->propGetIntN(target.value,kOfxImagePropBounds,4,target.bounds.data()) != kOfxStatOK ||
      property->propGetIntN(target.value,kOfxImagePropRegionOfDefinition,4,target.rod.data()) != kOfxStatOK ||
      property->propGetInt(target.value,kOfxImagePropRowBytes,0,&target.row) != kOfxStatOK ||
      target.bounds != target.rod || target.bounds[0] >= target.bounds[2] ||
      target.bounds[1] >= target.bounds[3] ||
      std::abs(static_cast<long long>(target.row)) <
          (static_cast<long long>(target.bounds[2])-target.bounds[0])*sizeof(OfxRGBAColourF)) { return false; }
  target.data=static_cast<OfxRGBAColourF*>(pointer);
  return true;
}
bool matchesTitleRod(const Image& source, OfxRectD rod, OfxPointD scale) {
  double par=0;
  if (property->propGetDouble(source.value,kOfxImagePropPixelAspectRatio,0,&par) != kOfxStatOK ||
      par <= 0 || scale.x <= 0 || scale.y <= 0) { return false; }
  const double expected[]{source.bounds[0]*par/scale.x, source.bounds[1]/scale.y,
                          source.bounds[2]*par/scale.x, source.bounds[3]/scale.y};
  const double actual[]{rod.x1,rod.y1,rod.x2,rod.y2};
  for (int i=0;i<4;++i) if (std::abs(expected[i]-actual[i]) > 1e-8) { return false; }
  return true;
}
bool renderTitle(OfxImageClipHandle source, OfxImageClipHandle output, double time, OfxPointD scale) {
  const double historical=time-1.5;
  OfxRectD before{}, after{};
  if (image->clipGetRegionOfDefinition(source,historical,&before) != kOfxStatOK) { return false; }
  Image past, repeated, result;
  if (!fetchTitleImage(past,source,historical) || !matchesTitleRod(past,before,scale) ||
      !fetchTitleImage(repeated,source,historical) || past.data != repeated.data ||
      !fetchTitleImage(result,output,time) ||
      image->clipGetRegionOfDefinition(source,historical,&after) != kOfxStatOK ||
      !matchesTitleRod(past,after,scale) || !log("title-source-pixels")) { return false; }
  for (int y=result.bounds[1];y<result.bounds[3];++y) {
    for (int x=result.bounds[0];x<result.bounds[2];++x) {
      result.at(x,y) = x>=past.bounds[0] && x<past.bounds[2] &&
                      y>=past.bounds[1] && y<past.bounds[3]
          ? past.at(x,y) : OfxRGBAColourF{0,0,0,0};
    }
  }
  return true;
}
// Independent consumer of a real upstream complete-image producer. Keep exact
// canonical oracles separate from the integer storage/stride/pointer oracles.
bool renderProducer(OfxImageClipHandle source, OfxImageClipHandle output, double time) {
  const double historical=time-1.5;
  Image current,result,past,again,view;
  if (!producerGeometry(source,historical) ||
      !fetchTitleImage(current,source,time) || !fetchTitleImage(result,output,time) ||
      current.bounds!=std::array<int,4>{0,0,4,3} || result.bounds!=current.bounds) { return false; }
  OfxRGBAColourF add{0,0,0,0};
  if (historical>=3) {
    OfxPropertySetHandle empty=nullptr;
    if (image->clipGetImage(source,historical,nullptr,&empty)!=kOfxStatFailed || empty) {
      if (empty) { image->clipReleaseImage(empty); }
      return false;
    }
  } else {
    const bool par=samplingOracle().par==1.5;
    const bool tiny=historical>=1;
    const std::array<int,4> expected=tiny ? std::array<int,4>{0,0,par ? 1 : 2,1}
        : par ? std::array<int,4>{-1,-2,4,3} : std::array<int,4>{-2,-2,10,4};
    if (!fetchTitleImage(past,source,historical) || past.bounds!=expected ||
        past.row!=-(expected[2]-expected[0])*int(sizeof(OfxRGBAColourF)) ||
        !fetchTitleImage(again,source,historical) || again.data!=past.data) { return false; }
    const OfxRectD demand=tiny ? OfxRectD{.125,1e-300,1.,1e-200} : OfxRectD{-1.5,-1.5,-.5,-.5};
    const std::array<int,4> subset=tiny ? std::array<int,4>{0,0,1,1}
        : par ? std::array<int,4>{-1,-1,0,0} : std::array<int,4>{-2,-2,0,0};
    void* pointer=nullptr;
    if (image->clipGetImage(source,historical,&demand,&view.value)!=kOfxStatOK || !view.value ||
        property->propGetPointer(view.value,kOfxImagePropData,0,&pointer)!=kOfxStatOK || !pointer ||
        property->propGetIntN(view.value,kOfxImagePropBounds,4,view.bounds.data())!=kOfxStatOK || view.bounds!=subset ||
        property->propGetIntN(view.value,kOfxImagePropRegionOfDefinition,4,view.rod.data())!=kOfxStatOK || view.rod!=expected ||
        property->propGetInt(view.value,kOfxImagePropRowBytes,0,&view.row)!=kOfxStatOK || view.row!=past.row) { return false; }
    view.data=static_cast<OfxRGBAColourF*>(pointer);
    if (&view.at(subset[0],subset[1])!=&past.at(subset[0],subset[1])) { return false; }
    char *wholeId=nullptr,*viewId=nullptr;
    if (property->propGetString(past.value,kOfxImagePropUniqueIdentifier,0,&wholeId)!=kOfxStatOK || !wholeId ||
        property->propGetString(view.value,kOfxImagePropUniqueIdentifier,0,&viewId)!=kOfxStatOK || !viewId ||
        std::strcmp(wholeId,viewId)) { return false; }
    std::atomic<bool> valid{true};
    std::array<std::thread,8> readers;
    for (auto& reader:readers) { reader=std::thread([&] {
      Image other;
      if (!producerGeometry(source,historical) || !fetchTitleImage(other,source,historical) ||
          other.data!=past.data) { valid.store(false); }
    }); }
    for (auto& reader:readers) { reader.join(); }
    if (!valid.load()) { return false; }
    add=past.at(expected[0],expected[1]);
  }
  if (!producerGeometry(source,historical) || !log("producer-source-held")) { return false; }
  for (int y=0;y<3;++y) for (int x=0;x<4;++x) {
    const auto& c=current.at(x,y);
    result.at(x,y)={c.r+add.r,c.g+add.g,c.b+add.b,c.a+add.a};
  }
  return true;
}
OfxStatus entry(const char* action, const void* raw, OfxPropertySetHandle in, OfxPropertySetHandle out) {
  try {
    if (!log(action)) { return kOfxStatFailed; }
    const char* nonTiled = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_NOTILED");
    const char* serialChain = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_SERIAL_CHAIN");
    const auto oracle = samplingOracle();
    if (!std::strcmp(action, kOfxActionLoad)) {
      property = static_cast<const OfxPropertySuiteV1*>(host->fetchSuite(host->host, kOfxPropertySuite, 1));
      image = static_cast<const OfxImageEffectSuiteV1*>(host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
      return property && image ? kOfxStatOK : kOfxStatErrMissingHostFeature;
    }
    if (!std::strcmp(action, kOfxActionUnload)) { return kOfxStatOK; }
    const auto handle = static_cast<OfxImageEffectHandle>(const_cast<void*>(raw));
    OfxPropertySetHandle props = nullptr;
    if (image->getPropertySet(handle, &props) != kOfxStatOK) { return kOfxStatErrBadHandle; }
    if (!std::strcmp(action, kOfxActionDescribe)) {
      property->propSetString(props, kOfxPropLabel, 0, "Temporal source delivery probe");
      property->propSetString(props, kOfxImageEffectPropSupportedContexts, 0, kOfxImageEffectContextFilter);
      property->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthFloat);
      property->propSetInt(props, kOfxImageEffectPropTemporalClipAccess, 0, 1);
      property->propSetInt(props, kOfxImageEffectPropSupportsMultiResolution, 0, 1);
      property->propSetInt(props, kOfxImageEffectPropSupportsTiles, 0,
                           nonTiled && !std::strcmp(nonTiled, "effect") ? 0 : 1);
      if (serialChain) {
        return property->propSetString(props, kOfxImageEffectPluginRenderThreadSafety,
                                       0, kOfxImageEffectRenderUnsafe);
      }
      return kOfxStatOK;
    }
    if (!std::strcmp(action, kOfxImageEffectActionDescribeInContext)) {
      for (const char* name : {"Source", "Output"}) {
        OfxPropertySetHandle clip = nullptr;
        if (image->clipDefine(handle, name, &clip) != kOfxStatOK) { return kOfxStatFailed; }
        property->propSetString(clip, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA);
        property->propSetInt(clip, kOfxImageEffectPropSupportsTiles, 0,
                             nonTiled && !std::strcmp(nonTiled, "clip") &&
                             !std::strcmp(name, "Source") ? 0 : 1);
        property->propSetInt(clip, kOfxImageEffectPropTemporalClipAccess, 0,
                            std::strcmp(name, "Source") == 0 ? 1 : 0);
      }
      return kOfxStatOK;
    }
    if (!std::strcmp(action, kOfxActionCreateInstance)) {
      auto* instance = new Instance;
      const auto status = property->propSetPointer(props, kOfxPropInstanceData, 0, instance);
      if (status != kOfxStatOK) { delete instance; }
      return status;
    }
    if (!std::strcmp(action, kOfxActionDestroyInstance)) {
      void* pointer = nullptr;
      if (property->propGetPointer(props, kOfxPropInstanceData, 0, &pointer) != kOfxStatOK) { return kOfxStatFailed; }
      delete static_cast<Instance*>(pointer);
      property->propSetPointer(props, kOfxPropInstanceData, 0, nullptr);
      return kOfxStatOK;
    }
    if (!std::strcmp(action, kOfxImageEffectActionGetFramesNeeded)) {
      void* pointer = nullptr;
      double time = 0;
      double initial[2]{};
      if (property->propGetPointer(props, kOfxPropInstanceData, 0, &pointer) != kOfxStatOK || !pointer ||
          property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
          property->propGetDoubleN(out, "OfxImageClipPropFrameRange_Source", 2, initial) != kOfxStatOK ||
          initial[0] != time || initial[1] != time) { return kOfxStatFailed; }
      OfxImageClipHandle source = nullptr;
      OfxPropertySetHandle forbidden = nullptr;
      if (image->clipGetHandle(handle, "Source", &source, nullptr) != kOfxStatOK ||
          image->clipGetImage(source, time, nullptr, &forbidden) != kOfxStatFailed || forbidden) {
        if (forbidden) { image->clipReleaseImage(forbidden); }
        return kOfxStatFailed;
      }
      if (serialChain) {
        const double sourceTime = time > 1.0 ? time - 1.0 : time;
        // The same Render demand can either be declared exactly or be a
        // legal discrete request inside a non-singleton continuous range.
        const double radius = time > 1.0 && !std::strcmp(serialChain, "range") ? .25 : 0.;
        const double range[]{sourceTime - radius, sourceTime + radius};
        auto& instance = *static_cast<Instance*>(pointer);
        instance.time = time;
        instance.dependenciesPrepared = true;
        return property->propSetDoubleN(out, "OfxImageClipPropFrameRange_Source", 2, range);
      }
      if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_TITLE") || producerMode()) {
        OfxRectD rod{};
        if (image->clipGetRegionOfDefinition(source,time-1.5,&rod) != kOfxStatOK ||
            (producerMode() && !producerGeometry(source,time-1.5)) ||
            !log(producerMode() ? "producer-source-geometry" : "title-source-geometry")) { return kOfxStatFailed; }
        const double range[]{time-1.5,time-1.5,time,time};
        if (property->propSetDoubleN(out,"OfxImageClipPropFrameRange_Source",4,range) != kOfxStatOK) {
          return kOfxStatFailed;
        }
        auto& instance=*static_cast<Instance*>(pointer);
        instance.time=time;
        instance.dependenciesPrepared=true;
        return kOfxStatOK;
      }
      if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_GEOMETRY")) {
        // Metadata is legal here, while the original image-fetch prohibition
        // above remains in force. Repeated reads must not evaluate any pixels.
        if (!sourceRods(source) || !sourceRods(source) || !log("source-rods-known")) {
          return kOfxStatFailed;
        }
      }
      const bool empty = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_EMPTY") != nullptr;
      if (empty && static_cast<Instance*>(pointer)->renders % 2 == 0 && !emptySourceRod(source)) {
        return kOfxStatFailed;
      }
      const double ranges[] = {-1.5, -1.5, time, time, 2.25, 2.25, 4.5, 4.5};
      const double invalid[] = {std::numeric_limits<double>::quiet_NaN(), time};
      const bool bad = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_BAD_DEPENDENCIES") != nullptr;
      if (property->propSetDoubleN(out, "OfxImageClipPropFrameRange_Source",
                                  bad ? 2 : empty ? 8 : 6, bad ? invalid : ranges) != kOfxStatOK) {
        return kOfxStatFailed;
      }
      auto& instance = *static_cast<Instance*>(pointer);
      instance.time = time;
      instance.dependenciesPrepared = true;
      return kOfxStatOK;
    }
    if (!std::strcmp(action, kOfxImageEffectActionGetRegionOfDefinition)) {
      if (serialChain || std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_TITLE") || producerMode()) {
        return kOfxStatReplyDefault;
      }
      const double rod[4] = {oracle.outputRod.x1,oracle.outputRod.y1,oracle.outputRod.x2,oracle.outputRod.y2};
      return property->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, rod);
    }
    if (!std::strcmp(action, kOfxImageEffectActionGetRegionsOfInterest) &&
        std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_DECLARED_ROI")) {
      const double roi[]{oracle.a.x1,oracle.a.y1,oracle.a.x2,oracle.a.y2};
      if (property->propSetDoubleN(out,"OfxImageClipPropRoI_Source",4,roi) != kOfxStatOK ||
          !log("declared-source-roi")) { return kOfxStatFailed; }
      return kOfxStatOK;
    }
    if (std::strcmp(action, kOfxImageEffectActionRender)) { return kOfxStatReplyDefault; }
    void* pointer = nullptr;
    OfxImageClipHandle source = nullptr, output = nullptr;
    double time = 0;
    if (property->propGetPointer(props, kOfxPropInstanceData, 0, &pointer) != kOfxStatOK || !pointer ||
        property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
        image->clipGetHandle(handle, "Source", &source, nullptr) != kOfxStatOK ||
        image->clipGetHandle(handle, "Output", &output, nullptr) != kOfxStatOK) { return kOfxStatFailed; }
    auto& instance = *static_cast<Instance*>(pointer);
    if (!instance.dependenciesPrepared || instance.time != time) { return kOfxStatFailed; }
    instance.dependenciesPrepared = false;
    if (serialChain) {
      const double sourceTime = time > 1.0 ? time - 1.0 : time;
      Image sourceImage, outputImage;
      std::array<int,4> window{};
      if (property->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window.data()) != kOfxStatOK ||
          !log(time > 1.0 ? "serial-consumer-render" : "serial-producer-render") ||
          !sourceImage.fetch(source, sourceTime, window) ||
          !outputImage.fetch(output, time, window)) { return kOfxStatFailed; }
      for (int y = window[1]; y < window[3]; ++y) {
        for (int x = window[0]; x < window[2]; ++x) {
          const auto& pixel = sourceImage.at(x, y);
          outputImage.at(x, y) = {pixel.r * 2.0f, pixel.g * 2.0f, pixel.b * 2.0f, pixel.a};
        }
      }
      return kOfxStatOK;
    }
    double scale[2]{};
    if (producerMode()) {
      if (property->propGetDoubleN(in,kOfxImageEffectPropRenderScale,2,scale)!=kOfxStatOK ||
          scale[0]!=oracle.scale.x || scale[1]!=oracle.scale.y ||
          !renderProducer(source,output,time)) { return kOfxStatFailed; }
      ++instance.renders;
      return kOfxStatOK;
    }
    if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_TITLE")) {
      if (property->propGetDoubleN(in,kOfxImageEffectPropRenderScale,2,scale) != kOfxStatOK ||
          !renderTitle(source,output,time,{scale[0],scale[1]})) { return kOfxStatFailed; }
      ++instance.renders;
      return kOfxStatOK;
    }
    if (property->propGetDoubleN(in,kOfxImageEffectPropRenderScale,2,scale) != kOfxStatOK ||
        scale[0]!=oracle.scale.x || scale[1]!=oracle.scale.y) {return kOfxStatFailed;}
    const bool declaredRoi = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_DECLARED_ROI") != nullptr;
    const OfxRectD currentDemand{0,0,3*oracle.par/oracle.scale.x,2/oracle.scale.y};
    Image current, past, future, result;
    const std::array<int, 4> outputBounds{-1, -1, 4, 3};
    if (!current.fetch(source, time, {0, 0, 3, 2},declaredRoi ? &currentDemand : nullptr) ||
        !result.fetch(output, time, outputBounds, &oracle.outputRod, 0, &outputBounds)) {
      return kOfxStatFailed;
    }
    if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_REGIONS")) {
      if (!renderRegions(source,current,result,instance.renders%2==1)) { return kOfxStatFailed; }
      ++instance.renders;
      return kOfxStatOK;
    }
    if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_EMPTY")) {
      // Alternate metadata-first and pixel-first across the same native owner.
      // Missing images must not fault that owner or release its current leases.
      for (int repeat = 0; repeat < 2; ++repeat) {
        OfxPropertySetHandle absent = nullptr;
        const auto status = image->clipGetImage(source, 4.5, nullptr, &absent);
        if (status != kOfxStatFailed || absent) {
          if (absent) { image->clipReleaseImage(absent); }
          return kOfxStatFailed;
        }
        if (!emptySourceRod(source)) { return kOfxStatFailed; }
      }
      if (!log("empty-source-absent")) { return kOfxStatFailed; }
    }
    if (nonTiled) {
      // Query actual instance properties, not only our descriptor writes. Either
      // independent opt-out must survive instance creation and force full RoD.
      OfxPropertySetHandle declared = props;
      int tiles = -1;
      if (!std::strcmp(nonTiled, "clip")) {
        if (image->clipGetPropertySet(source, &declared) != kOfxStatOK) { return kOfxStatFailed; }
      } else if (std::strcmp(nonTiled, "effect")) { return kOfxStatFailed; }
      if (property->propGetInt(declared, kOfxImageEffectPropSupportsTiles, 0, &tiles) != kOfxStatOK ||
          tiles != 0) { return kOfxStatFailed; }
      // Partial Canonical requests come first, before concurrent/full fetches
      // could warm a full-frame backing and mask incorrect upstream demand.
      const OfxRectD pastDemand{-1, 3, 0, 5}, futureDemand{5, -3, 7, -2};
      if (!past.fetch(source, -1.5, {-2, 3, 0, 6}, declaredRoi ? nullptr : &pastDemand) ||
          !future.fetch(source, 2.25, {4, -3, 8, -2}, &futureDemand) ||
          !log("non-tiled-first-full")) { return kOfxStatFailed; }
    }
    // Exercise late Source requests with both current and Output leases alive.
    // Fixture-only concurrent readers must share the same immutable image set.
    if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_THREADS")) {
      std::atomic<bool> valid{true};
      std::array<std::thread, 8> readers;
      for (auto& reader : readers) {
        reader = std::thread([&] {
          Image a, b;
          if ((std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_GEOMETRY") && !sourceRods(source)) ||
              !a.fetch(source, -1.5, {-2, 3, 0, 6}) ||
              !b.fetch(source, 2.25, {4, -3, 8, -2})) { valid.store(false); }
        });
      }
      for (auto& reader : readers) { reader.join(); }
      if (!valid.load()) { return kOfxStatFailed; }
    }
    if (!nonTiled && (!past.fetch(source, -1.5, {-2, 3, 0, 6}) ||
        !future.fetch(source, 2.25, {4, -3, 8, -2}))) { return kOfxStatFailed; }
    if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_GEOMETRY") && !sourceRods(source)) {
      return kOfxStatFailed;
    }
    const OfxRectD demand{-1, 3, 0, 5};
    Image view;
    char* wholeId = nullptr;
    char* viewId = nullptr;
    const std::array<int, 4> viewBounds = nonTiled ? past.bounds : std::array<int, 4>{-1, 3, 0, 5};
    if (!view.fetch(source, -1.5, viewBounds, &demand, 2) || view.rod != past.bounds ||
        (nonTiled && view.data != past.data) ||
        property->propGetString(past.value, kOfxImagePropUniqueIdentifier, 0, &wholeId) != kOfxStatOK ||
        property->propGetString(view.value, kOfxImagePropUniqueIdentifier, 0, &viewId) != kOfxStatOK ||
        !wholeId || !viewId || std::strcmp(wholeId, viewId)) { return kOfxStatFailed; }
    for (int y : {3, 4}) {
      if (&view.at(-1, y) != &past.at(-1, y) ||
          std::memcmp(&view.at(-1, y), &past.at(-1, y), sizeof(OfxRGBAColourF))) { return kOfxStatFailed; }
    }
    if (!log("sources-held")) { return kOfxStatFailed; }
    if (std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_WAIT")) {
      while (!image->abort(handle)) { std::this_thread::sleep_for(std::chrono::milliseconds(1)); }
      return kOfxStatFailed;
    }
    for (int i = 0; i < 6; ++i) {
      const auto& a = current.pixel(i);
      const auto& b = past.pixel((i + 1) % 6);
      const auto& c = future.pixel((i + 2) % 4);
      result.at(i % 3, 1 - i / 3) = {a.r + 2*b.r + 3*c.r, a.g + 2*b.g + 3*c.g,
                         a.b + 2*b.b + 3*c.b, a.a + 2*b.a + 3*c.a};
    }
    ++instance.renders;
    return kOfxStatOK;
  } catch (...) { return kOfxStatFailed; }
}
OfxPlugin plugin{kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.source-delivery", 1, 0, setHost, entry};
}
extern "C" {
OfxExport int OfxGetNumberOfPlugins() { return 1; }
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index == 0 ? &plugin : nullptr; }
}
