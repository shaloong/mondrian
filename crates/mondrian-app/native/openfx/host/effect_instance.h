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
    virtual const std::string &getDefaultOutputFielding() const;

    /// make a clip
    OFX::Host::ImageEffect::ClipInstance* newClipInstance(OFX::Host::ImageEffect::Instance* plugin,
                                                          OFX::Host::ImageEffect::ClipDescriptor* descriptor,
                                                          int index);


    /// vmessage
    virtual OfxStatus vmessage(const char* type,
                               const char* id,
                               const char* format,
                               va_list args);

    virtual OfxStatus setPersistentMessage(const char* type,
                                           const char* id,
                                           const char* format,
                                           va_list args);

    virtual OfxStatus clearPersistentMessage();

    // The size of the current project in canonical coordinates.
    // The size of a project is a sub set of the kOfxImageEffectPropProjectExtent. For example a
    // the size of this sub window.
    virtual void getProjectSize(double& xSize, double& ySize) const;

    // The offset of the current project in canonical coordinates.
    // The offset is related to the kOfxImageEffectPropProjectSize and is the offset from the origin
    // project offset is the offset to the bottom left hand corner of the letter box. The project
    // offset is in canonical coordinates.
    virtual void getProjectOffset(double& xOffset, double& yOffset) const;

    // The extent of the current project in canonical coordinates.
    // The extent is the size of the 'output' for the current project. See ProjectCoordinateSystems
    // for more information on the project extent. The extent is in canonical coordinates and only
    virtual void getProjectExtent(double& xSize, double& ySize) const;

    // The pixel aspect ratio of the current project
    virtual double getProjectPixelAspectRatio() const;

    // The duration of the effect
    // This contains the duration of the plug-in effect, in frames.
    virtual double getEffectDuration() const;

    // For an instance, this is the frame rate of the project the effect is in.
    virtual double getFrameRate() const;

    /// This is called whenever a param is changed by the plugin so that
    /// the recursive instanceChangedAction will be fed the correct frame
    virtual double getFrameRecursive() const;

    /// This is called whenever a param is changed by the plugin so that
    /// the recursive instanceChangedAction will be fed the correct
    /// renderScale
    virtual void getRenderScaleRecursive(double &x, double &y) const;


    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    // overridden for Param::SetInstance

    /// make a parameter instance
    ///
    /// Client host code needs to implement this
    virtual OFX::Host::Param::Instance* newParam(const std::string& name, OFX::Host::Param::Descriptor& Descriptor);

    /// Triggered when the plug-in calls OfxParameterSuiteV1::paramEditBegin
    ///
    /// Client host code needs to implement this
    virtual OfxStatus editBegin(const std::string& name);

    /// Triggered when the plug-in calls OfxParameterSuiteV1::paramEditEnd
    ///
    /// Client host code needs to implement this
    virtual OfxStatus editEnd();


    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    // overridden for Progress::ProgressI

    /// Start doing progress.
    virtual void progressStart(const std::string &message, const std::string &messageid);

    /// finish yer progress
    virtual void progressEnd();

    /// set the progress to some level of completion, returns
    /// false if you should abandon processing, true to continue
    virtual bool progressUpdate(double t);

    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    ////////////////////////////////////////////////////////////////////////////////
    // overridden for TimeLine::TimeLineI

    /// get the current time on the timeline. This is not necessarily the same
    /// time as being passed to an action (eg render)
    virtual double timeLineGetTime();

    /// set the timeline to a specific time
    virtual void timeLineGotoTime(double t);

    /// get the first and last times available on the effect's timeline
    virtual void timeLineGetBounds(double &t1, double &t2);

  };

}

#endif // HOST_DEMO_EFFECT_INSTANCE_H
