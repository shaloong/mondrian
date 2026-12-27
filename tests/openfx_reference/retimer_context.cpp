// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Actual HostSupport default-RoD dispatch with a native context-only plugin.
// Source geometry is deliberately recorded independently of pixels/FrameState.
// This component gate neither enables nor qualifies the Product Retimer path.
#include "ofxhPluginCache.h"
#include "ofxhImageEffectAPI.h"
#include "ofxhClip.h"
#include "ofxhParam.h"
#include "host_descriptor.h"
#include "effect_instance.h"
#include "image_clip.h"
#include <array>
#include <cmath>
#include <cstdio>
#include <limits>
#include <memory>
#include <stdexcept>
#include <cstdlib>

namespace {
void require(bool ok,const char* text) { if (!ok) { throw std::runtime_error(text); } }
void fixtureMode(const char* name,const char* value) {
#ifdef _WIN32
  require(_putenv_s(name,value ? value : "")==0,"set isolated fixture mode");
#else
  require((value ? setenv(name,value,1) : unsetenv(name))==0,"set isolated fixture mode");
#endif
}
struct Trace {
  MondrianOpenFx::FrameState frame;
  double sourceTime=0;
  int readStatus=kOfxStatOK;
  std::array<double,4> parameterTimes{}, sourceTimes{};
  unsigned parameterCalls=0, sourceCalls=0;
};
int query(const void* raw,int operation,double time,double,int,int,
          MondrianOpenFxQueryResult* result) {
  auto& trace=*static_cast<Trace*>(const_cast<void*>(raw));
  if (operation!=0 || !result || trace.parameterCalls==trace.parameterTimes.size()) { return kOfxStatErrValue; }
  trace.parameterTimes[trace.parameterCalls++]=time;
  if (trace.readStatus!=kOfxStatOK) { return trace.readStatus; }
  result->value[0]=trace.sourceTime;
  return kOfxStatOK;
}
class RecordedClip : public MondrianOpenFx::FilterClipInstance {
  Trace& trace;
public:
  RecordedClip(MondrianOpenFx::FilterEffectInstance* effect,
               OFX::Host::ImageEffect::ClipDescriptor* descriptor,Trace& observation)
      : FilterClipInstance(effect,descriptor),trace(observation) {}
  OfxRectD getRegionOfDefinition(OfxTime time) const override {
    require(std::isfinite(time) && trace.sourceCalls<trace.sourceTimes.size(),"bounded finite Source metadata request");
    trace.sourceTimes[trace.sourceCalls++]=time;
    return {time,2*time,time+1,2*time+2};
  }
};
class RecordedInstance : public MondrianOpenFx::FilterEffectInstance {
  Trace& trace;
public:
  RecordedInstance(OFX::Host::ImageEffect::ImageEffectPlugin* plugin,
                   OFX::Host::ImageEffect::Descriptor& descriptor,const std::string& context,
                   Trace& observation,MondrianOpenFx::AuxSuite& auxiliary)
      : FilterEffectInstance(plugin,descriptor,context,observation.frame,auxiliary),trace(observation) {}
  OFX::Host::ImageEffect::ClipInstance* newClipInstance(OFX::Host::ImageEffect::Instance* effect,
      OFX::Host::ImageEffect::ClipDescriptor* descriptor,int index) override {
    if (descriptor->getName()=="Source") { return new RecordedClip(this,descriptor,trace); }
    return FilterEffectInstance::newClipInstance(effect,descriptor,index);
  }
};
class ControlHost : public MondrianOpenFx::Host {
public:
  ControlHost() {
    // Component admission only. Production advertises Filter/Generator until
    // its Retimer clock/parameter/processing contracts are implemented.
    _properties.setStringProperty(kOfxImageEffectPropSupportedContexts,kOfxImageEffectContextRetimer,2);
  }
  OFX::Host::ImageEffect::Instance* newInstance(void* data,
      OFX::Host::ImageEffect::ImageEffectPlugin* plugin,
      OFX::Host::ImageEffect::Descriptor& descriptor,const std::string& context) override {
    require(data && (context==kOfxImageEffectContextRetimer || context==kOfxImageEffectContextFilter),"explicit context component instance");
    return new RecordedInstance(plugin,descriptor,context,*static_cast<Trace*>(data),auxiliary());
  }
};
void ownership(ControlHost& host,OFX::Host::ImageEffect::Instance& instance,
               OFX::Host::Param::Descriptor& descriptor,Trace& trace,bool mandated) {
  const auto* suite=static_cast<const OfxParameterSuiteV1*>(host.fetchSuite(kOfxParameterSuite,1));
  const auto* properties=static_cast<const OfxPropertySuiteV1*>(host.fetchSuite(kOfxPropertySuite,1));
  const auto* images=static_cast<const OfxImageEffectSuiteV1*>(host.fetchSuite(kOfxImageEffectSuite,1));
  OfxParamSetHandle set=nullptr; OfxParamHandle time=nullptr,ordinary=nullptr;
  OfxPropertySetHandle props=nullptr;
  require(suite && properties && images && images->getParamSet(instance.getHandle(),&set)==kOfxStatOK &&
      suite->paramGetHandle(set,kOfxImageEffectRetimerParamName,&time,&props)==kOfxStatOK &&
      suite->paramGetHandle(set,"UserGain",&ordinary,nullptr)==kOfxStatOK,"actual native parameter handles");
  auto* scalar=dynamic_cast<OFX::Host::Param::DoubleInstance*>(instance.getParam(kOfxImageEffectRetimerParamName));
  require(scalar,"scalar time parameter");
  for (double value : {1.25,-2.25}) {
    { MondrianOpenFx::ParameterAssignment assigning(trace.frame);
      require(scalar->set(value)==kOfxStatOK,"host assignment remains admitted"); }
    double before=0,after=0;
    require(suite->paramGetValue(time,&before)==kOfxStatOK && before==value,"host value published");
    const auto status=suite->paramSetValue(time,value+.5);
    std::printf("ownership mandated=%d plain_write=%d\n",mandated,status);
    require(status==(mandated ? kOfxStatErrUnsupported : kOfxStatOK),"context owns static SourceTime writes");
    require(suite->paramGetValue(time,&after)==kOfxStatOK && after==(mandated ? value : value+.5),"refused write preserves host value");
    require(suite->paramSetValueAtTime(time,trace.frame.info.frame,value)==
        (mandated ? kOfxStatErrUnsupported : kOfxStatOK),"current-time write respects context ownership");
    if (mandated) {
      require(suite->paramSetValueAtTime(time,trace.frame.info.frame+.5,value)==kOfxStatErrUnsupported &&
          suite->paramDeleteKey(time,trace.frame.info.frame)==kOfxStatErrUnsupported &&
          suite->paramDeleteAllKeys(time)==kOfxStatErrUnsupported &&
          suite->paramCopy(time,ordinary,0,nullptr)==kOfxStatErrUnsupported,"all plugin edits refuse on mandated parameter");
    }
  }
  for (OfxPropertySetHandle target : {props,descriptor.getPropHandle()}) {
    char* before=nullptr;
    require(properties->propGetString(target,kOfxPropLabel,0,&before)==kOfxStatOK && before,"read stable label");
    const std::string saved(before);
    const auto status=properties->propSetString(target,kOfxPropLabel,0,"Plugin runtime label");
    require(status==(mandated ? kOfxStatErrValue : kOfxStatOK),"context owns native parameter presentation");
    char* after=nullptr;
    require(properties->propGetString(target,kOfxPropLabel,0,&after)==kOfxStatOK && after &&
        std::string(after)==(mandated ? saved : "Plugin runtime label"),"label refusal preserves contents");
    if (mandated) {
      const char* labels[]{"Plugin runtime label"};
      const double minimum[]{-1};
      require(saved!="Plugin time label" && properties->propReset(target,kOfxPropLabel)==kOfxStatErrValue &&
          properties->propSetStringN(target,kOfxPropLabel,1,labels)==kOfxStatErrValue &&
          properties->propSetDoubleN(target,kOfxParamPropMin,1,minimum)==kOfxStatErrValue &&
          properties->propSetDouble(target,kOfxParamPropMin,0,-1)==kOfxStatErrValue &&
          properties->propSetString(target,kOfxParamPropParent,0,"PluginGroup")==kOfxStatErrValue,
          "host presentation/range cannot be reset or reparented");
    }
    void* pointer=nullptr;
    require(properties->propSetPointer(target,kOfxParamPropDataPtr,0,&trace)==kOfxStatOK &&
        properties->propGetPointer(target,kOfxParamPropDataPtr,0,&pointer)==kOfxStatOK && pointer==&trace,
        "plugin-private opaque parameter storage remains available");
  }
  require(suite->paramSetValue(ordinary,2.5)==kOfxStatOK,"unrelated control keeps ordinary write contract");
  if (mandated) {
    for (int mode : {1,2}) {
      trace.sourceTime=2.5; trace.parameterCalls=0;
      trace.frame.parameterSources[kOfxImageEffectRetimerParamName]={mode,mode==2 ? query : nullptr,mode==2 ? &trace : nullptr,1};
      require(suite->paramSetValue(time,3.5)==kOfxStatErrUnsupported,"sampled/curve source retains mandated ownership");
    }
    trace.frame.parameterSources.clear();
  }
  require(trace.frame.imageHandles==0,"parameter controls never acquire image owners");
}

void preferences(OFX::Host::ImageEffect::Instance& instance,bool retimer) {
  auto* source=instance.getClip("Source"); auto* output=instance.getClip("Output");
  require(source && output && source->getConnected() && output->getConnected(),"context connects its mandated Source/Output");
  const auto correct=[&] {
    return source->getPixelDepth()==kOfxBitDepthFloat && output->getPixelDepth()==kOfxBitDepthFloat &&
        source->getComponents()==kOfxImageComponentRGBA && output->getComponents()==kOfxImageComponentRGBA &&
        source->getAspectRatio()==output->getAspectRatio() && output->getPremult()==source->getPremult() &&
        instance.continuousSamples()==retimer && output->getContinuousSamples()==retimer && !source->getContinuousSamples();
  };
  fixtureMode("MONDRIAN_OPENFX_RETIMER_PREFERENCES",nullptr);
  require(instance.getClipPreferences() && correct(),"native context default clip preferences/continuous sampling");
  if (retimer) {
    for (const char* mode : {"premult","source_components","output_components","component_dimension","continuous_off"}) {
      fixtureMode("MONDRIAN_OPENFX_RETIMER_PREFERENCES",mode);
      require(!instance.getClipPreferences() && correct(),"Retimer format refusal preserves initialized native defaults");
      fixtureMode("MONDRIAN_OPENFX_RETIMER_PREFERENCES","same");
      require(instance.getClipPreferences() && correct(),"same-instance preference recovery");
    }
    fixtureMode("MONDRIAN_OPENFX_RETIMER_PREFERENCES","default_residual");
    require(instance.getClipPreferences() && correct(),"ReplyDefault residual preferences do not replace defaults");
  }
  fixtureMode("MONDRIAN_OPENFX_RETIMER_PREFERENCES","flags");
  require(instance.getClipPreferences() && instance.continuousSamples() && output->getContinuousSamples() &&
      !source->getContinuousSamples() && instance.isFrameVarying(),"declared temporal output flags remain usable");
  fixtureMode("MONDRIAN_OPENFX_RETIMER_PREFERENCES",nullptr);
}

int exercise(ControlHost& host,const char* binaryPath,const char* bundlePath,const std::string& scope) {
  fixtureMode("MONDRIAN_OPENFX_RETIMER_ROD_REPLY",nullptr);
  fixtureMode("MONDRIAN_OPENFX_RETIMER_PREFERENCES",nullptr);
  fixtureMode("MONDRIAN_OPENFX_RETIMER_SCHEMA",scope=="missing" || scope=="tuple" ? scope.c_str() : nullptr);
  OFX::Host::ImageEffect::PluginCache imageCache(host);
  OFX::Host::PluginCache cache;
  imageCache.registerInCache(cache);
  OFX::Host::PluginBinary binary(binaryPath,bundlePath,&cache);
  require(!binary.isInvalid() && binary.getNPlugins()==1,"one native Retimer probe");
  auto* plugin=dynamic_cast<OFX::Host::ImageEffect::ImageEffectPlugin*>(&binary.getPlugin(0));
  require(plugin && plugin->getIdentifier()=="org.mondrian.fixture.retimer","exact owned context fixture");
  Trace trace;
  trace.frame.info.frame=23.25; // Deliberately distinct from every query time.
  trace.frame.info.first_frame=-100; trace.frame.info.last_frame=100;
  trace.frame.info.frame_rate=24; trace.frame.info.width=trace.frame.info.height=1;
  trace.frame.info.pixel_aspect_ratio=1;
  trace.frame.info.render_scale[0]=trace.frame.info.render_scale[1]=1;
  trace.frame.info.project_width=trace.frame.info.project_height=1;
  trace.frame.info.project_pixel_aspect_ratio=2;
  if (scope!="geometry") {
    trace.frame.info.source_alpha=1;
    trace.frame.info.pixel_aspect_ratio=1.5;
    trace.frame.info.frame_rate=30000.0/1001.0;
  }
  const bool retimer=scope!="filter";
  const std::string context=retimer ? kOfxImageEffectContextRetimer : kOfxImageEffectContextFilter;
  auto* descriptor=plugin->getContext(context);
  require(descriptor,"explicit fixture descriptor");
  if (scope=="missing" || scope=="tuple") {
    bool refused=false;
    try {
      std::unique_ptr<OFX::Host::ImageEffect::Instance> invalid(plugin->createInstance(context,&trace));
      require(!invalid,"invalid mandatory SourceTime must not create an instance");
    } catch (const OFX::Host::Property::Exception& error) { refused=error.getStatus()==kOfxStatErrValue; }
    require(refused && trace.frame.imageHandles==0,"invalid mandated schema refuses before native Create");
    std::printf("RetimerContext PASS scope=%s; native component only\n",scope.c_str());
    return 0;
  }
  std::unique_ptr<OFX::Host::ImageEffect::Instance> instance(plugin->createInstance(context,&trace));
  require(instance && instance->createInstanceAction()==kOfxStatOK,"actual native Create");
  if (scope!="geometry") {
    if (scope=="ownership" || scope=="filter") {
      ownership(host,*instance,*descriptor->getParams().at(kOfxImageEffectRetimerParamName),trace,retimer);
    }
    if (scope=="preferences" || scope=="filter") { preferences(*instance,retimer); }
    instance.reset();
    std::printf("RetimerContext PASS scope=%s; native component only\n",scope.c_str());
    return 0;
  }
  require(dynamic_cast<OFX::Host::Param::DoubleInstance*>(instance->getParam(kOfxImageEffectRetimerParamName)),
          "mandated scalar Double SourceTime");
  trace.frame.parameterSources.emplace(kOfxImageEffectRetimerParamName,
      MondrianOpenFx::ParameterSource{2,query,&trace,1});
  struct Case { double output,source,first; std::array<double,4> rod; };
  const Case cases[]{
      {.25,8.5,8,{8,16,10,20}}, {5.25,-2.25,-3,{-3,-6,-1,-2}},
      {-5.5,0,0,{0,0,2,4}}, {8.5,8.5,8,{8,16,10,20}},
      {-2.25,-2.25,-3,{-3,-6,-1,-2}}};
  for (const auto& test:cases) {
    trace.sourceTime=test.source; trace.sourceCalls=trace.parameterCalls=0;
    ++trace.frame.parameterSources.at(kOfxImageEffectRetimerParamName).revision;
    OfxRectD rod{};
    const auto status=instance->getRegionOfDefinitionAction(test.output,{1,1},rod);
    std::printf("out=%.17g source=%.17g parameter_calls=%u source_calls=%u rod=(%.17g,%.17g,%.17g,%.17g)\n",
        test.output,test.source,trace.parameterCalls,trace.sourceCalls,rod.x1,rod.y1,rod.x2,rod.y2);
    require(status==kOfxStatReplyDefault && trace.parameterCalls==1 && trace.parameterTimes[0]==test.output,
            "default Retimer RoD must read SourceTime at requested output time");
    require(trace.sourceCalls==2 && trace.sourceTimes[0]==test.first && trace.sourceTimes[1]==test.first+1 &&
        std::array<double,4>{rod.x1,rod.y1,rod.x2,rod.y2}==test.rod,
        "default Retimer RoD must union the independently expected mapped neighbors");
    require(trace.frame.info.frame==23.25 && trace.frame.imageHandles==0,
            "metadata cannot replace current time or acquire pixels");
  }
  trace.sourceTime=8.5;
  for (const char* mode : {"partial","default_residual"}) {
    fixtureMode("MONDRIAN_OPENFX_RETIMER_ROD_REPLY",mode); trace.sourceCalls=trace.parameterCalls=0;
    OfxRectD rod{};
    const auto status=instance->getRegionOfDefinitionAction(.25,{1,1},rod);
    const bool handled=std::string(mode)=="partial";
    require(status==(handled ? kOfxStatOK : kOfxStatReplyDefault) &&
        trace.parameterCalls==1 && trace.parameterTimes[0]==.25 && trace.sourceCalls==2 &&
        std::array<double,4>{rod.x1,rod.y1,rod.x2,rod.y2}==
            std::array<double,4>{handled ? -10.0 : 8.0,16,10,20},
        "handled partial writes preserve defaults; ReplyDefault discards residual writes");
  }
  fixtureMode("MONDRIAN_OPENFX_RETIMER_ROD_REPLY",nullptr);
  const double integerLimit=std::ldexp(1.0,std::numeric_limits<double>::digits);
  for (const auto invalid:{std::numeric_limits<double>::quiet_NaN(),
      std::numeric_limits<double>::infinity(),-std::numeric_limits<double>::infinity(),
      integerLimit,-integerLimit-2.0}) {
    trace.sourceTime=invalid; trace.sourceCalls=trace.parameterCalls=0;
    const OfxRectD sentinel{-77,-66,-55,-44}; OfxRectD rod=sentinel;
    int failure=kOfxStatOK;
    try { instance->getRegionOfDefinitionAction(.25,{1,1},rod); }
    catch (const OFX::Host::Property::Exception& error) { failure=error.getStatus(); }
    require(failure==kOfxStatErrValue && trace.parameterCalls==1 && trace.sourceCalls==0 &&
        std::array<double,4>{rod.x1,rod.y1,rod.x2,rod.y2}==std::array<double,4>{sentinel.x1,sentinel.y1,sentinel.x2,sentinel.y2},
        "invalid/unrepresentable mapped neighbors refuse before Source work or output write");
  }
  trace.sourceTime=8.5; trace.readStatus=kOfxStatErrMemory;
  trace.sourceCalls=trace.parameterCalls=0;
  int failure=kOfxStatOK; OfxRectD rod{};
  try { instance->getRegionOfDefinitionAction(.25,{1,1},rod); }
  catch (const OFX::Host::Property::Exception& error) { failure=error.getStatus(); }
  require(failure==kOfxStatErrMemory && trace.parameterCalls==1 && trace.sourceCalls==0,
          "preserve parameter read failure without Source work");
  trace.readStatus=kOfxStatOK; trace.sourceCalls=trace.parameterCalls=0;
  require(instance->getRegionOfDefinitionAction(.25,{1,1},rod)==kOfxStatReplyDefault &&
      trace.sourceCalls==2 && rod.x1==8 && rod.x2==10,"same-instance metadata recovery");
  instance.reset();
  std::puts("RetimerContext PASS: mapped SourceTime queries/neighbors/negative and identity domains/refusal/recovery; no Product processing qualification");
  return 0;
}
}
int main(int argc,char** argv) {
  if (argc!=3 && argc!=4) { return 2; }
  const std::string scope=argc==4 ? argv[3] : "geometry";
  if (scope!="geometry" && scope!="ownership" && scope!="preferences" && scope!="filter" &&
      scope!="missing" && scope!="tuple") { return 2; }
  try { ControlHost host; return exercise(host,argv[1],argv[2],scope); }
  catch (const std::exception& error) { std::fprintf(stderr,"RetimerContext: %s\n",error.what()); }
  catch (const OFX::Host::Property::Exception& error) { std::fprintf(stderr,"RetimerContext SDK status=%d\n",error.getStatus()); }
  return 1;
}
