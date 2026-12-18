// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Real product C ABI; this gate never substitutes a context-only test Host.
#include "render.h"
#include "ofxPixels.h"
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <memory>
#include <stdexcept>
#include <string>

namespace {
void require(bool value,const char* message) {
  if (!value) { throw std::runtime_error(message); }
}
struct Session {
  MondrianOpenFxSession* value=nullptr;
  ~Session() { if (value) { mondrian_openfx_session_destroy(value); } }
};
constexpr std::array<std::array<double,2>,4> cases{{{23.25,4.25},{-2.75,9.5},{61,-3.25},{7,4.25}}};
int inspect(void* raw,const MondrianOpenFxParameterInfo* parameter) {
  if (std::strcmp(parameter->name,"SourceTime")) { return 0; }
  ++*static_cast<unsigned*>(raw);
  if (parameter->kind!=1 || parameter->secret!=1 || parameter->can_animate!=1 ||
      !std::isfinite(parameter->default_value[0]) || !std::isfinite(parameter->minimum[0]) ||
      !std::isfinite(parameter->maximum[0]) || parameter->default_value[0]<parameter->minimum[0] ||
      parameter->default_value[0]>parameter->maximum[0] ||
      std::string(parameter->label,parameter->label_length)=="Plugin time label") { return 1; }
  // This gate tests usable host metadata, not the host's UI default/range policy.
  // In particular, Describe must admit the mappings used by actual execution.
  for (const auto& test : cases) {
    if (test[1]<parameter->minimum[0] || test[1]>parameter->maximum[0]) { return 1; }
  }
  return 0;
}
int grant(const void*,size_t,size_t) { return 1; }
}

int main(int argc,char** argv) {
  try {
    require(argc==3,"native binary and bundle required");
    // Deliberate stable C ABI tag, independent of Rust enum representation.
    constexpr int context=2;
    constexpr const char* identifier="org.mondrian.fixture.retimer";
    std::array<char,256> label{};
    size_t labelLength=0;
    unsigned sourceParameters=0;
    auto notices=std::make_unique<MondrianOpenFxDescribeNotices>();
    require(mondrian_openfx_describe(argv[1],argv[2],identifier,1,0,context,label.data(),
        label.size(),&labelLength,inspect,&sourceParameters,notices.get())==0 && sourceParameters==1,
        "Retimer actual native description and host parameter metadata");

    constexpr int width=3,height=2;
    std::array<OfxRGBAColourF,width*height> current{},first{},second{},output{};
    for (size_t i=0;i<current.size();++i) {
      current[i]={20,30,40,1};
      first[i]={float(i+1)/8,-float(i+2)/16,2+float(i)/8,float(i+1)/16};
      second[i]={float(i+3)/4,float(i+2)/8,-float(i+1)/4,float(i+2)/8};
    }
    const auto savedFirst=first,savedSecond=second,savedCurrent=current;
    MondrianOpenFxFrameInfo info{};
    info.width=info.project_width=width;info.height=info.project_height=height;
    info.pixel_aspect_ratio=info.project_pixel_aspect_ratio=1;
    info.render_scale[0]=info.render_scale[1]=1;
    info.frame_rate=30000.0/1001;info.first_frame=-100;info.last_frame=100;
    info.frame=cases.front()[0];
    MondrianOpenFxParameter time{};
    time.name="SourceTime";time.kind=1;time.value[0]=cases.front()[1];
    const std::array<uint8_t,16> owner{1,3,5,7};
    Session session;
    require(mondrian_openfx_session_create(argv[1],argv[2],identifier,1,0,context,owner.data(),
        current.data(),sizeof(current),&info,&time,1,nullptr,&session.value)==0 && session.value,
        "Retimer actual native owner creation");
    const auto retained=session.value;
    auto report=std::make_unique<MondrianOpenFxRenderReport>();
    MondrianOpenFxInvocationControl control{};control.acquire_memory=grant;
    for (const auto& test : cases) {
      info.frame=test[0];time.value[0]=test[1];
      const double floor=std::floor(test[1]);
      const std::array<MondrianOpenFxSourceFrame,2> sources{{
          {floor,first.data(),sizeof(first),0,0,width,height,0,1,{0,0,width,height},{0,0,double(width),double(height)}},
          {floor+1,second.data(),sizeof(second),0,0,width,height,0,1,{0,0,width,height},{0,0,double(width),double(height)}}}};
      for (auto& pixel : output) { pixel={99,99,99,99}; }
      const int status=mondrian_openfx_session_render_sources(session.value,current.data(),output.data(),
          sizeof(output),&info,&time,1,report.get(),&control,nullptr,sources.data(),sources.size());
      std::printf("Retimer native frame=%g source=%g status=%d completion=%d\n",
          info.frame,time.value[0],status,report->completion);
      require(status==0 && report->completion==MONDRIAN_OPENFX_RENDER_FRAME && report->output_alpha==0,
          "mapped Retimer native frame, exact output association and complete publication");
      const float fraction=static_cast<float>(test[1]-floor);
      for (size_t i=0;i<output.size();++i) {
        const std::array<float,4> actual{output[i].r,output[i].g,output[i].b,output[i].a};
        const std::array<float,4> a{first[i].r,first[i].g,first[i].b,first[i].a};
        const std::array<float,4> b{second[i].r,second[i].g,second[i].b,second[i].a};
        for (size_t lane=0;lane<actual.size();++lane) {
          require(actual[lane]==a[lane]+fraction*(b[lane]-a[lane]),"independent complete HDR RGBA interpolation");
        }
      }
      require(session.value==retained && std::memcmp(first.data(),savedFirst.data(),sizeof(first))==0 &&
          std::memcmp(second.data(),savedSecond.data(),sizeof(second))==0 &&
          std::memcmp(current.data(),savedCurrent.data(),sizeof(current))==0,
          "same native owner and immutable current/temporal Source backing");
    }
    std::puts("RetimerExecution PASS: actual native context/metadata/mapped RGBA/seek/same owner; no Product graph qualification");
    return 0;
  } catch (const std::exception& error) {
    std::fprintf(stderr,"RetimerExecution failed: %s\n",error.what());return 1;
  }
}
