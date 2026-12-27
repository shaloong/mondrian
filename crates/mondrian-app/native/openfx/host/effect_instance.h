// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause

#ifndef HOST_DEMO_EFFECT_INSTANCE_H
#define HOST_DEMO_EFFECT_INSTANCE_H

#include "frame_state.h"
#include "aux_suite.h"
#include "viewer_overlay.h"
#include <memory>

namespace MondrianOpenFx {

  // class definition
  class FilterEffectInstance : public AuxRegistrationGuard, public OFX::Host::ImageEffect::Instance {
    FrameState& _frameState;
  public:
    const FrameState& frameState() const { return _frameState; }
    // One descriptor authority for cold metadata and live native instances.
    static bool prepareContextParameters(OFX::Host::ImageEffect::Descriptor& descriptor,
                                         const std::string& context);
    bool hostControlsParameter(const std::string& name) const;
    bool permitsParameterWrite(const std::string& name) const;
    int abort() override { return auxiliary().abort(getHandle()); }
    // A real current host editor, not Render timing metadata, opens the same
    // native instance. Matching End precedes SDK destruction/owner eviction.
    OfxStatus setInterfaceOpen(bool open);
    bool isInterfaceOpen() const { return _interfaceOpen; }
    OfxStatus closeInterface() noexcept;
    // Serialized on the existing effect owner. Canvas paint is read-only and
    // uses the geometry of the currently retained effect frame.
    OfxStatus drawViewerOverlay(const OverlayView&, const OverlayDrawSink*, bool& redraw) noexcept;
    OfxStatus inputViewerOverlay(const OverlayView&, const MondrianOpenFxOverlayInput&,
        void*, MondrianOpenFxOverlayEditEmit, MondrianOpenFxBytesEditEmit,
        MondrianOpenFxOverlayLabelEmit, bool captureKeyframes, bool& redraw, int& keyEditGroup) noexcept;
    OfxStatus closeViewerOverlay() noexcept;
#ifdef OFX_SUPPORTS_PARAMETRIC
    OfxStatus drawParametricBackground(std::string_view, const ParametricBackgroundView&,
        std::uint8_t*, std::size_t, bool&) noexcept;
#endif
    void prepareViewerParameterFrame(const MondrianOpenFxFrameInfo& info) noexcept;
    bool hasViewerOverlay() const noexcept { return static_cast<bool>(_viewerOverlay); }
    ~FilterEffectInstance() override;
  private:
    bool _interfaceOpen = false;
    std::unique_ptr<ViewerOverlay> _viewerOverlay;
    std::unique_ptr<OverlayParameterEdits> _overlayEdits;
    uint64_t _viewerGesture = 0;
    OfxTime _viewerGestureTime = 0;
    OfxPointD _viewerGestureScale{};
    std::string _viewerEditLabel;
    bool _viewerEditGroupOpen = false;
    bool _viewerKeyGesture = false;
    void retireViewerGesture() noexcept;
    bool canSyncPrivateData(PrivateParameterSync mode, bool captureBytes = false);
    OfxStatus syncPrivateData(OverlayParameterEdits&, PrivateParameterSync mode);
    OfxStatus pressButton(std::string_view name, OverlayParameterEdits& edits);
  public:
    OfxStatus capturePrivateState(void* context, MondrianOpenFxOverlayEditEmit emit,
                                  MondrianOpenFxBytesEditEmit emitBytes,
                                  std::string_view button = {}) noexcept;
    FilterEffectInstance(OFX::Host::ImageEffect::ImageEffectPlugin* plugin,
                     OFX::Host::ImageEffect::Descriptor& desc,
                     const std::string& context, FrameState& frameState, AuxSuite& auxiliary);

    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    // overridden for ImageEffect::Instance

    void setDefaultClipPreferences() override;
    void setCustomOutArgs(const std::string& action, OFX::Host::Property::Set& outArgs) override;
    OfxRectD outputRegionOfDefinition(OfxTime time);
    OfxRangeD defaultTimeDomain() const;
    OfxRangeD outputTimeDomain() const;
    OfxStatus getTimeDomainAction(OfxRangeD& range) override;
    bool privateDataNeedsSync();
    static void markPrivateDataSynced(OFX::Host::ImageEffect::Instance& instance);
    OfxStatus mainEntry(const char* action, const void* handle,
                        OFX::Host::Property::Set* inArgs,
                        OFX::Host::Property::Set* outArgs) override;

    /// get default output fielding. This is passed into the clip prefs action
    /// and  might be mapped (if the host allows such a thing)
    const std::string &getDefaultOutputFielding() const override;

    /// make a clip
    OFX::Host::ImageEffect::ClipInstance* newClipInstance(OFX::Host::ImageEffect::Instance* plugin,
                                                          OFX::Host::ImageEffect::ClipDescriptor* descriptor,
                                                          int index) override;


    /// vmessage
    OfxStatus vmessage(const char* type,
                       const char* id,
                       const char* format,
                       va_list args) override;

    OfxStatus setPersistentMessage(const char* type,
                                   const char* id,
                                   const char* format,
                                   va_list args) override;

    OfxStatus clearPersistentMessage() override;

    // The size of the current project in canonical coordinates.
    // The size of a project is a sub set of the kOfxImageEffectPropProjectExtent. For example a
    // the size of this sub window.
    void getProjectSize(double& xSize, double& ySize) const override;

    // The offset of the current project in canonical coordinates.
    // The offset is related to the kOfxImageEffectPropProjectSize and is the offset from the origin
    // project offset is the offset to the bottom left hand corner of the letter box. The project
    // offset is in canonical coordinates.
    void getProjectOffset(double& xOffset, double& yOffset) const override;

    // The extent of the current project in canonical coordinates.
    // The extent is the size of the 'output' for the current project. See ProjectCoordinateSystems
    // for more information on the project extent. The extent is in canonical coordinates and only
    void getProjectExtent(double& xSize, double& ySize) const override;

    // The pixel aspect ratio of the current project
    double getProjectPixelAspectRatio() const override;

    // The duration of the effect
    // This contains the duration of the plug-in effect, in frames.
    double getEffectDuration() const override;

    // For an instance, this is the frame rate of the project the effect is in.
    double getFrameRate() const override;

    /// This is called whenever a param is changed by the plugin so that
    /// the recursive instanceChangedAction will be fed the correct frame
    double getFrameRecursive() const override;

    /// This is called whenever a param is changed by the plugin so that
    /// the recursive instanceChangedAction will be fed the correct
    /// renderScale
    void getRenderScaleRecursive(double &x, double &y) const override;


    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    // overridden for Param::SetInstance

    /// make a parameter instance
    ///
    /// Client host code needs to implement this
    OFX::Host::Param::Instance* newParam(const std::string& name, OFX::Host::Param::Descriptor& Descriptor) override;

    /// Triggered when the plug-in calls OfxParameterSuiteV1::paramEditBegin
    ///
    /// Client host code needs to implement this
    OfxStatus editBegin(const std::string& name) override;

    /// Triggered when the plug-in calls OfxParameterSuiteV1::paramEditEnd
    ///
    /// Client host code needs to implement this
    OfxStatus editEnd() override;


    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    // overridden for Progress::ProgressI

    /// Start doing progress.
    void progressStart(const std::string &message, const std::string &messageid) override;

    /// finish yer progress
    void progressEnd() override;

    /// set the progress to some level of completion, returns
    /// false if you should abandon processing, true to continue
    bool progressUpdate(double t) override;

    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    // overridden for TimeLine::TimeLineI

    /// get the current time on the timeline. This is not necessarily the same
    /// time as being passed to an action (eg render)
    double timeLineGetTime() override;

    /// set the timeline to a specific time
    void timeLineGotoTime(double t) override;

    /// get the first and last times available on the effect's timeline
    void timeLineGetBounds(double &t1, double &t2) override;

  };

}

#endif // HOST_DEMO_EFFECT_INSTANCE_H
