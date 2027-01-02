//! # mondrian-media
//!
//! 媒体处理核心模块。负责：
//! - 媒体文件探针（格式/编解码/元数据）
//! - 视频帧解码（当前为 FFmpeg CPU RGBA 路径；硬解/零拷贝必须通过显式 residency 诊断证明）
//! - 音频采样解码与混合
//! - 预览帧缓存与解码调度
//! - 代理文件生成（Proxy）

mod approved_bmx;
mod approved_provider_command;
pub use approved_bmx::{
    prepare_bmx_runtime, prepare_bmx_runtime_for_phase, ApprovedBmxCommand, ApprovedBmxTool,
    BmxRuntimeHandle, PreparedBmxRuntime,
};
pub mod audio;
pub use approved_provider_command::{
    prepare_regulatory_pse_runtime, ApprovedProviderFile, ApprovedProviderRuntimeCleanupReceipt,
    ApprovedRegulatoryPseCommand, PreparedRegulatoryPseRuntime, RegulatoryPseRuntimeAdmission,
};
mod audio_device;
mod audio_output;
mod audio_playback;
pub mod audio_source;
mod camera_raw;
#[cfg(mondrian_ffmpeg_7_1)]
mod d3d12va_abi;
pub mod decoder;
mod ffmpeg_command;
mod ffmpeg_runtime;
mod ffmpeg_tools;
mod h264_metadata;
pub mod info;
mod media_probe_process;
pub mod multilevel_cache;
pub mod named_plane;
#[cfg(windows)]
mod native_process_job;
mod owner_lifetime;
mod packet_identity;
pub mod preview;
mod process_supervisor;
pub mod proxy;
#[cfg(feature = "validation")]
mod qualified_ffmpeg;
mod resident_encode;
mod wave_timecode;
pub mod waveform;

pub use audio::{
    probe_realtime_audio_output_contract, AudioBuffer, RealtimeAudioOutputActivation,
    RealtimeAudioOutputActivationOutcome, RealtimeAudioOutputControlError,
    RealtimeAudioOutputEnqueueError, RealtimeAudioOutputQuiescenceToken,
    RealtimeAudioOutputSnapshot,
};
pub use audio_device::{
    discover_realtime_audio_output_devices, RealtimeAudioCandidateCounts,
    RealtimeAudioChannelSemantics, RealtimeAudioOutputAccessPolicy, RealtimeAudioOutputContract,
    RealtimeAudioOutputDeviceCatalog, RealtimeAudioOutputDeviceDescriptor,
    RealtimeAudioOutputDeviceEvidence, RealtimeAudioOutputDeviceId,
    RealtimeAudioOutputDeviceIdError, RealtimeAudioOutputDeviceSelection,
    RealtimeAudioOutputDiscoveryFailure, RealtimeAudioOutputOpenFailure,
    RealtimeAudioOutputOpenFailureCode, RealtimeAudioOutputShareMode, RealtimeAudioSampleFormat,
    RealtimeAudioSupportedBufferSize,
};
pub use audio_output::{
    RealtimeAudioOutputEvent, RealtimeAudioOutputLossReason, RealtimeAudioOutputShutdownEvidence,
};
#[cfg(feature = "validation")]
pub use audio_playback::AudioPlaybackValidationError;
pub use audio_playback::{
    handoff_unqualified_audio_pcm_renderer, validate_audio_playback_anchor,
    AudioNativeObservationPollRefusal, AudioNativeParameterQueryCompletion,
    AudioNativePortNamesSource, AudioOutputAdapter, AudioOutputLifecycleDiagnostics,
    AudioOutputLossSnapshot, AudioPcmCompletionSubscription, AudioPcmContinuity,
    AudioPcmContinuityModel, AudioPcmLoopPosition, AudioPcmNativeAuthorHandoff,
    AudioPcmNativeAuthorHandoffContinuity, AudioPcmNativeAuthorHandoffIntent,
    AudioPcmNativeAuthorHandoffMode, AudioPcmNativeAuthorHandoffOutcome,
    AudioPcmNativeAuthorHandoffRefusal, AudioPcmNativeAuthorHandoffStatus,
    AudioPcmNativeAuthorResumeKey, AudioPcmNativeAuthorTerminalBatchOutcome,
    AudioPcmNativeAuthorTerminalBatchStatus, AudioPcmNativeAuthorTerminalPrepareError,
    AudioPcmNativeOwnerBindingRefusal, AudioPcmNativeOwnerBindingStatus,
    AudioPcmNativeReprepareHandoff, AudioPcmNativeReprepareRefusal, AudioPcmNativeReprepareStatus,
    AudioPcmRenderGeneration, AudioPcmRenderOutcome, AudioPcmRenderRequest, AudioPcmRenderer,
    AudioPcmSourceCloseStatus, AudioPcmSourceCloseTicket, AudioPcmSourceCloseVerification,
    AudioPlayback, AudioPlaybackConfig, AudioPlaybackConfigError, AudioPlaybackCreateError,
    AudioPlaybackError, AudioPlaybackEvent, AudioPlaybackMode, AudioPlaybackPoll,
    AudioPlaybackProducerScheduling, AudioPlaybackShutdownError, AudioPlaybackShutdownEvidence,
    AudioPlaybackSnapshot, AudioPlaybackState, AudioRenderRecoveryDisposition,
    AUDIO_PLAYBACK_PRODUCER_STACK_BYTES,
};
pub use audio_source::{
    AudioDecoderStartupShutdownEvidence, AudioSourceCache, AudioSourceCacheConfig,
    AudioSourceCacheDiagnostics, AudioSourceCacheShutdownEvidence, AudioSourceReader,
    AudioSourceSelection,
};
pub use camera_raw::probe_camera_raw_metadata;
pub use decoder::{
    resolve_decoded_video_range, DecodedFrameResidency, DecodedGpuFrameHandleKind,
    DecodedVideoChromaLocation, DecodedVideoMatrix, DecodedVideoRange, DecodedVideoRangeContract,
    DecodedVideoSampling, DecodedVideoSurfaceChromaSubsampling, DecodedVideoSurfaceColorModel,
    DecodedVideoSurfaceDescriptor, DecodedVideoSurfaceFormat, DecodedVideoSurfaceNumericEncoding,
    DecodedVideoSurfacePlaneLayout, HwAccelBackend, HwAccelCodecConfigMethods,
    HwAccelCodecConfigProbe, HwAccelDeviceContextProbe, HwAccelDeviceSelector, HwAccelPixelFormat,
    HwAccelProbe, HwDeviceContextPool, HwDeviceContextPoolDiagnostics, HwDeviceContextPoolPolicy,
    RendererHwAccelDeviceContext, RendererHwAccelDeviceContextCreateError,
    RendererHwAccelDeviceContextInstallError,
};
pub use ffmpeg_command::{
    media_helper_command, qualified_media_helper_path, FfmpegChild, FfmpegCommand,
    SupervisedCommand,
};
pub use ffmpeg_runtime::verify_ffmpeg_runtime;
pub use ffmpeg_tools::{ffmpeg_command, ffprobe_command, FfmpegCommandError};
pub use info::{
    interpret_video_color_metadata, is_picture_file_extension, parse_video_color_metadata_hint,
    probe_media_info, AudioStreamInfo, DetectedColorInterpretation, MediaInfo, MediaProbeSnapshot,
    ProvenVideoSampling, VideoCodecProfile, VideoColorDetectionMethod, VideoColorDiagnostic,
    VideoColorDiagnosticIssueAggregate, VideoColorDiagnosticIssueSummary,
    VideoColorInterpretationConfidence, VideoColorInterpretationEvidence,
    VideoColorInterpretationWarning, VideoColorMetadata, VideoColorMetadataDeclaration,
    VideoColorMetadataHint, VideoColorMetadataHintAuthority, VideoColorMetadataHintScope,
    VideoColorSpaceSource, VideoColorTag, VideoHdrMetadataSummary, VideoHdrSideDataKind,
    VideoStreamInfo,
};
pub use media_probe_process::{
    prepare_media_probe_isolated, run_media_probe_worker, IsolatedMediaProbeError,
    IsolatedMediaProbeSnapshot, MEDIA_PROBE_WORKER_ARGUMENT,
};
pub use multilevel_cache::{CacheTier, MultiLevelCache, ResolvedMediaPath};
pub use packet_identity::{
    capture_video_packet_identity, capture_video_packet_identity_cancellable, VideoPacketIdentity,
    VideoPacketIdentityError,
};
pub use preview::{
    clear_thread_local_preview_decode_session, decode_preview_frame_cancellable,
    preview_decode_backend, preview_decode_cpu_budget, run_preview_demux_worker,
    CameraRawDecodeIntent, CpuYuvChromaPlaneLayout, CpuYuvChromaPlanes, CpuYuvChromaSubsampling,
    CpuYuvFrame, CpuYuvPlane, CpuYuvSampleFormat, DecodedRgbaAlphaMode, DecodedRgbaEncoding,
    DecodedRgbaFrameContract, FfmpegD3D11TextureView, FfmpegD3D12TextureView,
    FfmpegNativeDecodedFrameResource, FfmpegNativeDecodedFrameResourceError, FloatRgbaFrame,
    MediaFileChangeStamp, MediaFileFingerprint, MediaFileObjectIdentity, PreviewCompactCpuYuvHint,
    PreviewCvPixelBuffer, PreviewDecodeAccessMode, PreviewDecodeAdaptiveHints,
    PreviewDecodeAlphaPresence, PreviewDecodeBackend, PreviewDecodeCancellation,
    PreviewDecodeCancellationCheckpoint, PreviewDecodeCancellationCheckpointEvidence,
    PreviewDecodeCancellationEvidence, PreviewDecodeCancellationSource, PreviewDecodeContractError,
    PreviewDecodeCpuBudget, PreviewDecodeDiagnostics, PreviewDecodeExecutionObserver,
    PreviewDecodeExecutionPath, PreviewDecodeExecutionProgress, PreviewDecodeExecutionStage,
    PreviewDecodeKey, PreviewDecodeOutcome, PreviewDecodePath, PreviewDecodePayloadRequirement,
    PreviewDecodeRepresentation, PreviewDecodeRequest, PreviewDecodeSeekStrategy,
    PreviewDecodeSelectionClock, PreviewDecodeSessionContext, PreviewDecodeSessionContextBootstrap,
    PreviewDecodeSessionDisposition, PreviewDecodeSessionFamily,
    PreviewDecodeSessionResidencyConfig, PreviewDecodeSource, PreviewDecodeStageDurations,
    PreviewDecodeTemporalSelection, PreviewDecodeThreadingKind, PreviewDecodeWorkerResources,
    PreviewHardwareDecodeBlocker, PreviewHardwareDecodeCpuTransferStatus,
    PreviewHardwareDecodeDecision, PreviewHardwareDecodeRequest,
    PreviewIsolatedDemuxExecutionEvidence, PreviewNativeDecodeFallback, PreviewNativeDecodedFrame,
    PreviewNativeDecodedFrameError, PreviewNativeDecodedFrameHandle,
    PreviewNativeDecodedFrameResource, PreviewNativeSurfaceHint, PreviewPlaybackDirection,
    PreviewRepresentationQuality, PreviewScrubAdaptiveClass, PreviewSeekIndexCache,
    PreviewSeekIndexCacheDiagnostics, PreviewSeekIndexCachePolicy, PreviewSeekIndexSource,
    PreviewSourceColorContract, PreviewSourceFieldProcessing, PreviewSourceSampleIdentity,
    PreviewTemporalExtentSource, RgbaFrame, Unorm16RgbaFrame,
};
#[cfg(target_os = "linux")]
pub use preview::{
    FfmpegDrmPrimeFrame, FfmpegDrmPrimeLayer, FfmpegDrmPrimeObject, FfmpegDrmPrimePlane,
};
pub use process_supervisor::{
    run_supervised_command, run_supervised_command_streaming_stdout, run_supervised_command_while,
    SupervisedChild, SupervisedProcessCleanupReceipt, SupervisedProcessError,
    SupervisedProcessOutput, SupervisedProcessPolicy, SupervisedProcessStage,
    SupervisedProcessStream, SupervisedProcessTerminationEvidence, SupervisedStreamCapture,
};
pub use proxy::{
    ProxyArtifactManifest, ProxyArtifactSettings, ProxyCodec, ProxyColorContract,
    ProxyColorContractError, ProxyConfig, ProxyEncodingProfile, ProxyGenerationError,
    ProxyGenerationOutcome, ProxyGenerator, ProxyPublicationEvidence, ProxyPublicationFailure,
    ProxyPublicationFailureKind, ProxyPublicationPhase, ProxyResolution, ProxySourceFingerprint,
    ProxyStatus,
};
#[cfg(feature = "validation")]
pub use qualified_ffmpeg::{
    install_process_ffmpeg_toolchain, shutdown_process_ffmpeg_toolchain_until,
    PreparedFfmpegToolchain, QualifiedFfmpegRuntimeFileExpectation,
    QualifiedFfmpegRuntimeFileReceipt, QualifiedFfmpegShutdownReceipt,
    QualifiedFfmpegToolExpectation, QualifiedFfmpegToolKind, QualifiedFfmpegToolReceipt,
    QualifiedFfmpegToolchainError,
};
#[cfg(target_os = "linux")]
pub use resident_encode::{
    CudaResidentEncodeInputFrame, CudaResidentEncodeReadyFrame, CudaResidentEncodeSurfaceView,
    CudaResidentHevcEncoderSession, CudaResidentHevcEncoderSessionDiagnostics,
};
pub use resident_encode::{
    D3D12ResidentEncodeInputFrame, D3D12ResidentEncodeReadyFrame, D3D12ResidentHevcEncoderSession,
    D3D12ResidentHevcEncoderSessionDiagnostics, ResidentEncodeBitDepth,
    ResidentEncodeChromaLocation, ResidentEncodeCodec, ResidentEncodeColorimetry,
    ResidentEncodeError, ResidentVideoEncoderConfig,
};
pub use waveform::{
    WaveformAnalysisError, WaveformEnvelope, WaveformEnvelopeBuilder, MAX_WAVEFORM_WIDTH,
};

#[cfg(target_os = "linux")]
pub use preview::FfmpegCudaFrameView;

#[cfg(test)]
mod pcm_allocation_probe;

mod pcm_journal;
pub use pcm_journal::{AudioRetainedPcmError, AudioRetainedPcmEvidence, AudioRetainedPcmWindow};

#[cfg(target_os = "macos")]
pub use resident_encode::{
    MetalResidentEncodeDeviceRoot, MetalResidentEncodeInputFrame, MetalResidentEncodeReadyFrame,
    MetalResidentEncodeSurfaceView, VideoToolboxResidentVideoEncoderSession,
    VideoToolboxResidentVideoEncoderSessionDiagnostics,
};
