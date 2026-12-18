// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Independent context/processing fixture, not a third-party qualification.
#include "ofxCore.h"
#include "ofxImageEffect.h"
#include "ofxParam.h"
#include "ofxProperty.h"
#include <cstring>
#include <initializer_list>
#include <cstdlib>
#include <cmath>


namespace {
OfxHost* host = nullptr;
const OfxPropertySuiteV1* property = nullptr;
const OfxImageEffectSuiteV1* image = nullptr;
const OfxParameterSuiteV1* parameter = nullptr;
void setHost(OfxHost* value) { host = value; }
OfxStatus sourceTime(OfxImageEffectHandle effect, OfxPropertySetHandle in, double& value) {
  OfxParamSetHandle parameters=nullptr;
  OfxParamHandle time=nullptr;
  double outputTime=0;
  if (image->getParamSet(effect,&parameters)!=kOfxStatOK ||
      parameter->paramGetHandle(parameters,kOfxImageEffectRetimerParamName,&time,nullptr)!=kOfxStatOK ||
      property->propGetDouble(in,kOfxPropTime,0,&outputTime)!=kOfxStatOK ||
      parameter->paramGetValueAtTime(time,outputTime,&value)!=kOfxStatOK || !std::isfinite(value)) {
    return kOfxStatFailed;
  }
  return kOfxStatOK;
}
struct Image {
  OfxPropertySetHandle value=nullptr;
  ~Image() { if (value) { image->clipReleaseImage(value); } }
};
OfxStatus render(OfxImageEffectHandle effect, OfxPropertySetHandle in) {
  double mapped=0, outputTime=0;
  OfxImageClipHandle source=nullptr, output=nullptr;
  Image first, second, destination;
  if (sourceTime(effect,in,mapped)!=kOfxStatOK ||
      property->propGetDouble(in,kOfxPropTime,0,&outputTime)!=kOfxStatOK ||
      image->clipGetHandle(effect,"Source",&source,nullptr)!=kOfxStatOK ||
      image->clipGetHandle(effect,"Output",&output,nullptr)!=kOfxStatOK ||
      image->clipGetImage(source,std::floor(mapped),nullptr,&first.value)!=kOfxStatOK ||
      image->clipGetImage(source,std::floor(mapped)+1,nullptr,&second.value)!=kOfxStatOK ||
      image->clipGetImage(output,outputTime,nullptr,&destination.value)!=kOfxStatOK) { return kOfxStatFailed; }
  void* data[3]{};
  int stride[3]{}, bounds[3][4]{}, window[4]{};
  OfxPropertySetHandle images[]{first.value,second.value,destination.value};
  for (int i=0;i<3;++i) {
    if (!images[i] || property->propGetPointer(images[i],kOfxImagePropData,0,&data[i])!=kOfxStatOK ||
        !data[i] || property->propGetInt(images[i],kOfxImagePropRowBytes,0,&stride[i])!=kOfxStatOK ||
        property->propGetIntN(images[i],kOfxImagePropBounds,4,bounds[i])!=kOfxStatOK) { return kOfxStatFailed; }
  }
  if (property->propGetIntN(in,kOfxImageEffectPropRenderWindow,4,window)!=kOfxStatOK) { return kOfxStatFailed; }
  for (const auto& box : bounds) {
    if (window[0]<box[0] || window[1]<box[1] || window[2]>box[2] || window[3]>box[3]) { return kOfxStatFailed; }
  }
  const float blend=static_cast<float>(mapped-std::floor(mapped));
  for (int y=window[1];y<window[3];++y) {
    float* rows[3]{};
    for (int i=0;i<3;++i) {
      rows[i]=reinterpret_cast<float*>(static_cast<char*>(data[i])+(y-bounds[i][1])*stride[i]);
    }
    for (int x=window[0];x<window[2];++x) {
      for (int channel=0;channel<4;++channel) {
        rows[2][4*(x-bounds[2][0])+channel]=
            (1-blend)*rows[0][4*(x-bounds[0][0])+channel]+blend*rows[1][4*(x-bounds[1][0])+channel];
      }
    }
  }
  return kOfxStatOK;
}
OfxStatus entry(const char* action, const void* raw, OfxPropertySetHandle in,
                OfxPropertySetHandle out) {
  if (!std::strcmp(action,kOfxActionLoad)) {
    property=static_cast<const OfxPropertySuiteV1*>(host->fetchSuite(host->host,kOfxPropertySuite,1));
    image=static_cast<const OfxImageEffectSuiteV1*>(host->fetchSuite(host->host,kOfxImageEffectSuite,1));
    parameter=static_cast<const OfxParameterSuiteV1*>(host->fetchSuite(host->host,kOfxParameterSuite,1));
    return property && image && parameter ? kOfxStatOK : kOfxStatErrMissingHostFeature;
  }
  if (!std::strcmp(action,kOfxActionUnload) || !std::strcmp(action,kOfxActionCreateInstance) ||
      !std::strcmp(action,kOfxActionDestroyInstance)) { return kOfxStatOK; }
  const auto effect=static_cast<OfxImageEffectHandle>(const_cast<void*>(raw));
  if (!std::strcmp(action,kOfxActionDescribe)) {
    OfxPropertySetHandle props=nullptr;
    if (image->getPropertySet(effect,&props)!=kOfxStatOK) { return kOfxStatFailed; }
    property->propSetString(props,kOfxPropLabel,0,"Retimer metadata probe");
    property->propSetString(props,kOfxImageEffectPropSupportedContexts,0,kOfxImageEffectContextRetimer);
    property->propSetString(props,kOfxImageEffectPropSupportedContexts,1,kOfxImageEffectContextFilter);
    property->propSetString(props,kOfxImageEffectPropSupportedPixelDepths,0,kOfxBitDepthFloat);
    property->propSetInt(props,kOfxImageEffectPropTemporalClipAccess,0,1);
    return kOfxStatOK;
  }
  if (!std::strcmp(action,kOfxImageEffectActionDescribeInContext)) {
    char* context=nullptr;
    if (property->propGetString(in,kOfxImageEffectPropContext,0,&context)!=kOfxStatOK ||
        !context || (std::strcmp(context,kOfxImageEffectContextRetimer) &&
                     std::strcmp(context,kOfxImageEffectContextFilter))) { return kOfxStatErrUnsupported; }
    for (const char* name : {"Source","Output"}) {
      OfxPropertySetHandle props=nullptr;
      if (image->clipDefine(effect,name,&props)!=kOfxStatOK ||
          property->propSetString(props,kOfxImageEffectPropSupportedComponents,0,kOfxImageComponentRGBA)!=kOfxStatOK) {
        return kOfxStatFailed;
      }
      if (!std::strcmp(name,"Source") &&
          property->propSetInt(props,kOfxImageEffectPropTemporalClipAccess,0,1)!=kOfxStatOK) { return kOfxStatFailed; }
    }
    OfxParamSetHandle parameters=nullptr;
    if (image->getParamSet(effect,&parameters)!=kOfxStatOK) { return kOfxStatFailed; }
    // The context mandates this name/type. Its value/UI belongs to the host.
    const char* schema=std::getenv("MONDRIAN_OPENFX_RETIMER_SCHEMA");
    if (schema && !std::strcmp(schema,"missing")) {
      return parameter->paramDefine(parameters,kOfxParamTypeDouble,"UserGain",nullptr);
    }
    if (schema && !std::strcmp(schema,"tuple")) {
      return parameter->paramDefine(parameters,kOfxParamTypeDouble2D,kOfxImageEffectRetimerParamName,nullptr);
    }
    OfxPropertySetHandle props=nullptr;
    if (parameter->paramDefine(parameters,kOfxParamTypeDouble,kOfxImageEffectRetimerParamName,&props)!=kOfxStatOK ||
        parameter->paramDefine(parameters,kOfxParamTypeDouble,"UserGain",nullptr)!=kOfxStatOK) { return kOfxStatFailed; }
    // A host must ignore this presentation/range on its mandated parameter,
    // while the same name in the ordinary Filter context remains plugin-owned.
    if (property->propSetString(props,kOfxPropLabel,0,"Plugin time label")!=kOfxStatOK ||
        property->propSetDouble(props,kOfxParamPropMin,0,-4)!=kOfxStatOK ||
        property->propSetDouble(props,kOfxParamPropMax,0,4)!=kOfxStatOK) { return kOfxStatFailed; }
    return kOfxStatOK;
  }
  if (!std::strcmp(action,kOfxImageEffectActionGetClipPreferences)) {
    const char* mode=std::getenv("MONDRIAN_OPENFX_RETIMER_PREFERENCES");
    if (!mode) { return kOfxStatReplyDefault; }
    OfxStatus status=kOfxStatOK;
    if (!std::strcmp(mode,"premult") || !std::strcmp(mode,"default_residual")) {
      status=property->propSetString(out,kOfxImageEffectPropPreMultiplication,0,kOfxImageUnPreMultiplied);
    } else if (!std::strcmp(mode,"source_components") || !std::strcmp(mode,"output_components")) {
      status=property->propSetString(out,!std::strcmp(mode,"source_components") ?
          "OfxImageClipPropComponents_Source" : "OfxImageClipPropComponents_Output",0,kOfxImageComponentAlpha);
    } else if (!std::strcmp(mode,"component_dimension")) {
      status=property->propSetString(out,"OfxImageClipPropComponents_Output",1,kOfxImageComponentRGBA);
    } else if (!std::strcmp(mode,"continuous_off")) {
      status=property->propSetInt(out,kOfxImageClipPropContinuousSamples,0,0);
    } else if (!std::strcmp(mode,"flags")) {
      status=property->propSetInt(out,kOfxImageClipPropContinuousSamples,0,1);
      if (status==kOfxStatOK) { status=property->propSetInt(out,kOfxImageEffectFrameVarying,0,1); }
    } else if (std::strcmp(mode,"same")) { return kOfxStatErrValue; }
    if (status!=kOfxStatOK) { return status; }
    return !std::strcmp(mode,"default_residual") ? kOfxStatReplyDefault : kOfxStatOK;
  }
  if (!std::strcmp(action,kOfxImageEffectActionGetRegionOfDefinition)) {
    const char* mode=std::getenv("MONDRIAN_OPENFX_RETIMER_ROD_REPLY");
    if (mode) {
      if (std::strcmp(mode,"partial") && std::strcmp(mode,"default_residual")) { return kOfxStatErrValue; }
      if (property->propSetDouble(out,kOfxImageEffectPropRegionOfDefinition,0,-10)!=kOfxStatOK) {
        return kOfxStatFailed;
      }
      if (!std::strcmp(mode,"partial")) { return kOfxStatOK; }
    }
    return kOfxStatReplyDefault;
  }
  if (!std::strcmp(action,kOfxImageEffectActionGetFramesNeeded)) {
    double mapped=0;
    if (sourceTime(effect,in,mapped)!=kOfxStatOK) { return kOfxStatFailed; }
    const double range[]{std::floor(mapped),std::floor(mapped)+1};
    return property->propSetDoubleN(out,"OfxImageClipPropFrameRange_Source",2,range);
  }
  if (!std::strcmp(action,kOfxImageEffectActionRender)) { return render(effect,in); }
  return kOfxStatReplyDefault;
}
OfxPlugin plugin{kOfxImageEffectPluginApi,1,"org.mondrian.fixture.retimer",1,0,setHost,entry};
}
extern "C" {
OfxExport int OfxGetNumberOfPlugins() { return 1; }
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index==0 ? &plugin : nullptr; }
}
