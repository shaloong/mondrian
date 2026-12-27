cmake_minimum_required(VERSION 3.20)
project(mondrian_openfx_basic_reference LANGUAGES CXX)

set(OPENFX_SOURCE_DIR "" CACHE PATH "Official OpenFX checkout at the pinned revision")
if(NOT IS_DIRECTORY "${OPENFX_SOURCE_DIR}")
  message(FATAL_ERROR "Set OPENFX_SOURCE_DIR to an official OpenFX checkout")
endif()

find_package(Git REQUIRED)
execute_process(
  COMMAND "${GIT_EXECUTABLE}" -C "${OPENFX_SOURCE_DIR}" rev-parse HEAD
  RESULT_VARIABLE OPENFX_GIT_RESULT
  OUTPUT_VARIABLE OPENFX_COMMIT
  OUTPUT_STRIP_TRAILING_WHITESPACE)
if(NOT OPENFX_GIT_RESULT EQUAL 0 OR
   NOT OPENFX_COMMIT STREQUAL "e40728885390ec16276d11e00025de9b4282060c")
  message(FATAL_ERROR "The official OpenFX checkout must be at e40728885390ec16276d11e00025de9b4282060c")
endif()

if(APPLE)
  set(OPENFX_ARCH_DIR "MacOS")
elseif(WIN32)
  set(OPENFX_ARCH_DIR "Win64")
elseif(UNIX)
  set(OPENFX_ARCH_DIR "Linux-x86-64")
else()
  message(FATAL_ERROR "Unsupported OpenFX reference platform")
endif()

set(OPENFX_BUNDLE_DIR "${CMAKE_BINARY_DIR}/Basic.ofx.bundle" CACHE PATH
    "Output location of the external reference bundle")
set(OPENFX_BINARY_DIR "${OPENFX_BUNDLE_DIR}/Contents/${OPENFX_ARCH_DIR}")

add_library(Basic MODULE "${OPENFX_SOURCE_DIR}/Examples/Basic/basic.cpp")
target_compile_features(Basic PRIVATE cxx_std_17)
target_include_directories(Basic PRIVATE
  "${OPENFX_SOURCE_DIR}/include"
  "${OPENFX_SOURCE_DIR}/Examples/include")
set_target_properties(Basic PROPERTIES
  PREFIX ""
  SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${OPENFX_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${OPENFX_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${OPENFX_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${OPENFX_BINARY_DIR}")

file(MAKE_DIRECTORY "${OPENFX_BUNDLE_DIR}/Contents")
configure_file("${OPENFX_SOURCE_DIR}/Examples/Basic/Info.plist"
  "${OPENFX_BUNDLE_DIR}/Contents/Info.plist" COPYONLY)

# The unmodified Custom example uses legacy OpenGL for its crosshair Interact.
find_package(OpenGL QUIET)
if(TARGET OpenGL::GL AND EXISTS "${OPENFX_SOURCE_DIR}/Examples/Custom/custom.cpp")
  set(OPENFX_CUSTOM_BINARY_DIR "${CMAKE_BINARY_DIR}/Custom.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
  add_library(Custom MODULE "${OPENFX_SOURCE_DIR}/Examples/Custom/custom.cpp")
  target_compile_features(Custom PRIVATE cxx_std_17)
  target_include_directories(Custom PRIVATE "${OPENFX_SOURCE_DIR}/include")
  target_link_libraries(Custom PRIVATE OpenGL::GL)
  set_target_properties(Custom PROPERTIES PREFIX "" SUFFIX ".ofx"
    LIBRARY_OUTPUT_DIRECTORY "${OPENFX_CUSTOM_BINARY_DIR}"
    LIBRARY_OUTPUT_DIRECTORY_RELEASE "${OPENFX_CUSTOM_BINARY_DIR}"
    RUNTIME_OUTPUT_DIRECTORY "${OPENFX_CUSTOM_BINARY_DIR}"
    RUNTIME_OUTPUT_DIRECTORY_RELEASE "${OPENFX_CUSTOM_BINARY_DIR}")
  if(APPLE)
    configure_file("${OPENFX_SOURCE_DIR}/Examples/Custom/Info.plist"
      "${OPENFX_CUSTOM_BINARY_DIR}/../Info.plist" COPYONLY)
  endif()
endif()

# Instrumented test fixture is separate from the untouched official reference.
set(OPENFX_PROBE_BUNDLE_DIR "${CMAKE_BINARY_DIR}/SessionProbe.ofx.bundle")
set(OPENFX_PROBE_BINARY_DIR "${OPENFX_PROBE_BUNDLE_DIR}/Contents/${OPENFX_ARCH_DIR}")
add_library(SessionProbe MODULE session_probe.cpp)
target_compile_features(SessionProbe PRIVATE cxx_std_17)
if(MSVC)
  target_compile_options(SessionProbe PRIVATE /utf-8)
endif()
target_include_directories(SessionProbe PRIVATE
  "${OPENFX_SOURCE_DIR}" "${OPENFX_SOURCE_DIR}/include"
  "${OPENFX_SOURCE_DIR}/Examples/include")
set_target_properties(SessionProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${OPENFX_PROBE_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${OPENFX_PROBE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${OPENFX_PROBE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${OPENFX_PROBE_BINARY_DIR}")
file(MAKE_DIRECTORY "${OPENFX_PROBE_BUNDLE_DIR}/Contents")
configure_file("${OPENFX_SOURCE_DIR}/Examples/Basic/Info.plist"
  "${OPENFX_PROBE_BUNDLE_DIR}/Contents/Info.plist" COPYONLY)

# Binary default transport witness, with two classes sharing one catalog worker.
set(BYTES_DEFAULT_BINARY_DIR "${CMAKE_BINARY_DIR}/BytesDefaultProbe.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
add_library(BytesDefaultProbe MODULE bytes_default_probe.cpp)
target_compile_features(BytesDefaultProbe PRIVATE cxx_std_17)
target_include_directories(BytesDefaultProbe PRIVATE "${OPENFX_SOURCE_DIR}/include")
set_target_properties(BytesDefaultProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${BYTES_DEFAULT_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${BYTES_DEFAULT_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${BYTES_DEFAULT_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${BYTES_DEFAULT_BINARY_DIR}")

set(BYTES_CURVE_BINARY_DIR "${CMAKE_BINARY_DIR}/BytesCurveProbe.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
add_library(BytesCurveProbe MODULE bytes_default_probe.cpp)
target_compile_features(BytesCurveProbe PRIVATE cxx_std_17)
target_include_directories(BytesCurveProbe PRIVATE "${OPENFX_SOURCE_DIR}/include")
set_target_properties(BytesCurveProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${BYTES_CURVE_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${BYTES_CURVE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${BYTES_CURVE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${BYTES_CURVE_BINARY_DIR}")
target_compile_definitions(BytesCurveProbe PRIVATE MONDRIAN_BYTES_CURVE_PROBE)

set(CUSTOM_CURVE_BINARY_DIR "${CMAKE_BINARY_DIR}/CustomCurveProbe.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
add_library(CustomCurveProbe MODULE custom_curve_probe.cpp)
target_compile_features(CustomCurveProbe PRIVATE cxx_std_17)
target_include_directories(CustomCurveProbe PRIVATE "${OPENFX_SOURCE_DIR}/include")
set_target_properties(CustomCurveProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${CUSTOM_CURVE_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${CUSTOM_CURVE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${CUSTOM_CURVE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${CUSTOM_CURVE_BINARY_DIR}")

find_package(Threads REQUIRED)
target_link_libraries(SessionProbe PRIVATE Threads::Threads)

# Actual resident IPC delivery calibration, kept separate from real temporal
# compatibility claims and from the untouched official SDK example.
set(SOURCE_DELIVERY_BINARY_DIR "${CMAKE_BINARY_DIR}/SourceDeliveryProbe.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
add_library(SourceDeliveryProbe MODULE source_delivery_probe.cpp)
target_compile_features(SourceDeliveryProbe PRIVATE cxx_std_17)
target_include_directories(SourceDeliveryProbe PRIVATE "${OPENFX_SOURCE_DIR}/include")
target_link_libraries(SourceDeliveryProbe PRIVATE Threads::Threads)
set_target_properties(SourceDeliveryProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${SOURCE_DELIVERY_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${SOURCE_DELIVERY_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${SOURCE_DELIVERY_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${SOURCE_DELIVERY_BINARY_DIR}")

# Small native ownership control: actual tracked HostSupport and product Host,
# with test-only global allocator failure injection in the executable.
set(MONDRIAN_OPENFX_HOST "${CMAKE_CURRENT_LIST_DIR}/../../crates/mondrian-app/native/openfx")
add_executable(PropertyReadBounds EXCLUDE_FROM_ALL property_read_bounds.cpp
  "${MONDRIAN_OPENFX_HOST}/vendor/host/src/ofxhPropertySuite.cpp")
target_compile_features(PropertyReadBounds PRIVATE cxx_std_17)
target_include_directories(PropertyReadBounds PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include")
if(MSVC)
  target_compile_options(PropertyReadBounds PRIVATE /EHsc /utf-8)
endif()
add_executable(InteractLifetime EXCLUDE_FROM_ALL interact_lifetime.cpp
  "${MONDRIAN_OPENFX_HOST}/vendor/host/src/ofxhInteract.cpp"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/src/ofxhPropertySuite.cpp")
target_compile_features(InteractLifetime PRIVATE cxx_std_17)
target_include_directories(InteractLifetime PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include")
if(MSVC)
  target_compile_options(InteractLifetime PRIVATE /EHsc /utf-8)
endif()
add_library(OpenFxLegacyGlSurface STATIC EXCLUDE_FROM_ALL
  "${MONDRIAN_OPENFX_HOST}/host/legacy_gl_surface.cpp")
target_compile_features(OpenFxLegacyGlSurface PRIVATE cxx_std_17)
target_link_libraries(OpenFxLegacyGlSurface PRIVATE ${CMAKE_DL_LIBS})
if(WIN32)
  target_compile_definitions(OpenFxLegacyGlSurface PRIVATE NOMINMAX)
  target_link_libraries(OpenFxLegacyGlSurface PRIVATE opengl32 user32 gdi32)
elseif(APPLE)
  find_library(MONDRIAN_TEST_OPENGL_FRAMEWORK OpenGL REQUIRED)
  target_link_libraries(OpenFxLegacyGlSurface PRIVATE ${MONDRIAN_TEST_OPENGL_FRAMEWORK})
endif()

if(TARGET OpenGL::GL AND (NOT CMAKE_SYSTEM_NAME STREQUAL "Linux" OR TARGET OpenGL::EGL))
  add_executable(ParametricBackground EXCLUDE_FROM_ALL legacy_gl_surface.cpp
    "${MONDRIAN_OPENFX_HOST}/host/parametric_background.cpp"
    "${MONDRIAN_OPENFX_HOST}/vendor/host/src/ofxhInteract.cpp"
    "${MONDRIAN_OPENFX_HOST}/vendor/host/src/ofxhPropertySuite.cpp")
  target_compile_features(ParametricBackground PRIVATE cxx_std_17)
  target_include_directories(ParametricBackground PRIVATE
    "${MONDRIAN_OPENFX_HOST}/host"
    "${MONDRIAN_OPENFX_HOST}/vendor/include"
    "${MONDRIAN_OPENFX_HOST}/vendor/host/include")
  target_link_libraries(ParametricBackground PRIVATE OpenFxLegacyGlSurface OpenGL::GL Threads::Threads ${CMAKE_DL_LIBS})
  if(CMAKE_SYSTEM_NAME STREQUAL "Linux")
    target_link_libraries(ParametricBackground PRIVATE OpenGL::EGL)
  elseif(WIN32)
    target_compile_definitions(ParametricBackground PRIVATE NOMINMAX)
    target_link_libraries(ParametricBackground PRIVATE user32 gdi32)
  endif()
endif()
add_executable(ImageDomain EXCLUDE_FROM_ALL image_domain.cpp)
target_compile_features(ImageDomain PRIVATE cxx_std_17)
target_include_directories(ImageDomain PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/host")
add_executable(FramePixels EXCLUDE_FROM_ALL frame_pixels.cpp)
target_compile_features(FramePixels PRIVATE cxx_std_17)
target_include_directories(FramePixels PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/host")
add_executable(NamedInputBindings EXCLUDE_FROM_ALL named_input_bindings.cpp)
target_compile_features(NamedInputBindings PRIVATE cxx_std_17)
target_compile_definitions(NamedInputBindings PRIVATE NOMINMAX)
target_include_directories(NamedInputBindings PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/host")
target_link_libraries(NamedInputBindings PRIVATE Threads::Threads)
if(MSVC)
  target_compile_options(NamedInputBindings PRIVATE /EHsc /utf-8)
endif()
add_executable(ImageMemoryOwnership EXCLUDE_FROM_ALL image_memory_ownership.cpp)
target_compile_features(ImageMemoryOwnership PRIVATE cxx_std_17)
target_compile_definitions(ImageMemoryOwnership PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
set_target_properties(ImageMemoryOwnership PROPERTIES INTERPROCEDURAL_OPTIMIZATION FALSE)
target_include_directories(ImageMemoryOwnership PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
set(MONDRIAN_OPENFX_TEST_HOST_SOURCES)
foreach(source ofxhBinary ofxhClip ofxhHost ofxhImageEffect ofxhImageEffectAPI
    ofxhInteract ofxhMemory ofxhParam ofxhPluginAPICache ofxhPluginCache
    ofxhPropertySuite ofxhUtilities)
  list(APPEND MONDRIAN_OPENFX_TEST_HOST_SOURCES "${MONDRIAN_OPENFX_HOST}/vendor/host/src/${source}.cpp")
endforeach()
foreach(source image_clip effect_instance host_descriptor parameter_instance thread_suite aux_suite viewer_overlay)
  list(APPEND MONDRIAN_OPENFX_TEST_HOST_SOURCES "${MONDRIAN_OPENFX_HOST}/host/${source}.cpp")
endforeach()
target_sources(ImageMemoryOwnership PRIVATE ${MONDRIAN_OPENFX_TEST_HOST_SOURCES})
if(MSVC)
  target_compile_options(ImageMemoryOwnership PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(ImageMemoryOwnership PRIVATE shell32)
endif()
target_link_libraries(ImageMemoryOwnership PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
add_dependencies(ImageMemoryOwnership Basic)
enable_testing()
add_test(NAME OpenFxImageMemoryOwnership
  COMMAND ImageMemoryOwnership "$<TARGET_FILE:Basic>" "${OPENFX_BUNDLE_DIR}")
set_tests_properties(OpenFxImageMemoryOwnership PROPERTIES TIMEOUT 60)

set(OVERLAY_PROBE_BINARY_DIR "${CMAKE_BINARY_DIR}/ViewerOverlayProbe.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
add_library(ViewerOverlayProbe MODULE EXCLUDE_FROM_ALL viewer_overlay_probe.cpp)
target_compile_features(ViewerOverlayProbe PRIVATE cxx_std_17)
target_include_directories(ViewerOverlayProbe PRIVATE "${MONDRIAN_OPENFX_HOST}/vendor/include")
if(TARGET OpenGL::GL)
  target_compile_definitions(ViewerOverlayProbe PRIVATE MONDRIAN_PARAMETRIC_BACKGROUND_PROBE)
  target_link_libraries(ViewerOverlayProbe PRIVATE OpenGL::GL)
endif()
set_target_properties(ViewerOverlayProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${OVERLAY_PROBE_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${OVERLAY_PROBE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${OVERLAY_PROBE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${OVERLAY_PROBE_BINARY_DIR}")
add_executable(ViewerOverlay EXCLUDE_FROM_ALL viewer_overlay.cpp ${MONDRIAN_OPENFX_TEST_HOST_SOURCES})
add_dependencies(ViewerOverlay ViewerOverlayProbe)
if(APPLE)
  file(GENERATE OUTPUT "${OVERLAY_PROBE_BINARY_DIR}/../Info.plist" CONTENT [=[
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>ViewerOverlayProbe.ofx</string>
<key>CFBundlePackageType</key><string>BNDL</string>
<key>CFBundleIdentifier</key><string>org.mondrian.fixture.viewer-overlay</string>
</dict></plist>
]=])
endif()
target_compile_features(ViewerOverlay PRIVATE cxx_std_17)
target_compile_definitions(ViewerOverlay PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(ViewerOverlay PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
target_link_libraries(ViewerOverlay PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
if(MSVC)
  target_compile_options(ViewerOverlay PRIVATE /EHsc /utf-8)
  target_compile_options(ViewerOverlayProbe PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(ViewerOverlay PRIVATE shell32)
endif()

# Exercise the real product C ABI and the same native owners/actions. Do not
# substitute a second host or include the ownership harness's allocator/main.
add_executable(LegacyViewerOverlay EXCLUDE_FROM_ALL legacy_viewer_overlay.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES} "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
target_compile_features(LegacyViewerOverlay PRIVATE cxx_std_17)
target_compile_definitions(LegacyViewerOverlay PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(LegacyViewerOverlay PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
target_link_libraries(LegacyViewerOverlay PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
if(MSVC)
  target_compile_options(LegacyViewerOverlay PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(LegacyViewerOverlay PRIVATE shell32)
endif()
if(TARGET Custom)
  add_dependencies(LegacyViewerOverlay Custom)
endif()

add_executable(FramePreparation EXCLUDE_FROM_ALL frame_preparation.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES} "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
target_compile_features(FramePreparation PRIVATE cxx_std_17)
target_compile_definitions(FramePreparation PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(FramePreparation PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(FramePreparation PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(FramePreparation PRIVATE shell32)
endif()
target_link_libraries(FramePreparation PRIVATE Threads::Threads ${CMAKE_DL_LIBS})

add_executable(TemporalThirdParty EXCLUDE_FROM_ALL temporal_third_party.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES} "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
target_compile_features(TemporalThirdParty PRIVATE cxx_std_17)
target_compile_definitions(TemporalThirdParty PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(TemporalThirdParty PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(TemporalThirdParty PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(TemporalThirdParty PRIVATE shell32)
endif()
target_link_libraries(TemporalThirdParty PRIVATE Threads::Threads ${CMAKE_DL_LIBS})

# Actual HostSupport dependency action with an independent protocol fixture.
add_executable(FrameDependencies EXCLUDE_FROM_ALL frame_dependencies.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES})
target_compile_features(FrameDependencies PRIVATE cxx_std_17)
target_compile_definitions(FrameDependencies PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(FrameDependencies PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(FrameDependencies PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(FrameDependencies PRIVATE shell32)
endif()
target_link_libraries(FrameDependencies PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
add_executable(SourceFrameBindings EXCLUDE_FROM_ALL source_frame_bindings.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES})
target_compile_features(SourceFrameBindings PRIVATE cxx_std_17)
target_compile_definitions(SourceFrameBindings PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(SourceFrameBindings PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(SourceFrameBindings PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(SourceFrameBindings PRIVATE shell32)
endif()
target_link_libraries(SourceFrameBindings PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
add_executable(BytesParameters EXCLUDE_FROM_ALL bytes_parameters.cpp ${MONDRIAN_OPENFX_TEST_HOST_SOURCES}
  "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
target_compile_features(BytesParameters PRIVATE cxx_std_17)
target_compile_definitions(BytesParameters PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(BytesParameters PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
target_link_libraries(BytesParameters PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
if(MSVC)
  target_compile_options(BytesParameters PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(BytesParameters PRIVATE shell32)
endif()
add_executable(RetimerContext EXCLUDE_FROM_ALL retimer_context.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES})
target_compile_features(RetimerContext PRIVATE cxx_std_17)
target_compile_definitions(RetimerContext PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(RetimerContext PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(RetimerContext PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(RetimerContext PRIVATE shell32)
endif()
target_link_libraries(RetimerContext PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
add_executable(RetimerExecution EXCLUDE_FROM_ALL retimer_execution.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES} "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
target_compile_features(RetimerExecution PRIVATE cxx_std_17)
target_compile_definitions(RetimerExecution PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(RetimerExecution PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(RetimerExecution PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(RetimerExecution PRIVATE shell32)
endif()
target_link_libraries(RetimerExecution PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
add_executable(SourceImageExecution EXCLUDE_FROM_ALL source_image_execution.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES} "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
target_compile_features(SourceImageExecution PRIVATE cxx_std_17)
target_compile_definitions(SourceImageExecution PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(SourceImageExecution PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include"
  "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
  "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(SourceImageExecution PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(SourceImageExecution PRIVATE shell32)
endif()
target_link_libraries(SourceImageExecution PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
add_executable(TransitionExecution EXCLUDE_FROM_ALL transition_execution.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES} "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
target_compile_features(TransitionExecution PRIVATE cxx_std_17)
target_compile_definitions(TransitionExecution PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(TransitionExecution PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/vendor/host/include" "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(TransitionExecution PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(TransitionExecution PRIVATE shell32)
endif()
target_link_libraries(TransitionExecution PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
add_executable(DissolveReference EXCLUDE_FROM_ALL dissolve_reference.cpp
  ${MONDRIAN_OPENFX_TEST_HOST_SOURCES} "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
target_compile_features(DissolveReference PRIVATE cxx_std_17)
target_compile_definitions(DissolveReference PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
target_include_directories(DissolveReference PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/vendor/host/include" "${MONDRIAN_OPENFX_HOST}/host")
if(MSVC)
  target_compile_options(DissolveReference PRIVATE /EHsc /utf-8)
endif()
if(WIN32)
  target_link_libraries(DissolveReference PRIVATE shell32)
endif()
target_link_libraries(DissolveReference PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
set(TRANSITION_PROBE_BINARY_DIR "${CMAKE_BINARY_DIR}/TransitionProbe.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
add_library(TransitionProbe MODULE transition_probe.cpp)
target_compile_features(TransitionProbe PRIVATE cxx_std_17)
target_include_directories(TransitionProbe PRIVATE "${OPENFX_SOURCE_DIR}/include")
if(MSVC)
  target_compile_options(TransitionProbe PRIVATE /EHsc /utf-8)
endif()
set_target_properties(TransitionProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${TRANSITION_PROBE_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${TRANSITION_PROBE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${TRANSITION_PROBE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${TRANSITION_PROBE_BINARY_DIR}")
set(RETIMER_PROBE_BINARY_DIR "${CMAKE_BINARY_DIR}/RetimerProbe.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
add_library(RetimerProbe MODULE retimer_probe.cpp)
target_compile_features(RetimerProbe PRIVATE cxx_std_17)
target_include_directories(RetimerProbe PRIVATE "${OPENFX_SOURCE_DIR}/include")
set_target_properties(RetimerProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${RETIMER_PROBE_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${RETIMER_PROBE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${RETIMER_PROBE_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${RETIMER_PROBE_BINARY_DIR}")
set(OPENFX_DEPENDENCIES_BUNDLE_DIR "${CMAKE_BINARY_DIR}/FrameDependenciesProbe.ofx.bundle")
set(OPENFX_DEPENDENCIES_BINARY_DIR "${OPENFX_DEPENDENCIES_BUNDLE_DIR}/Contents/${OPENFX_ARCH_DIR}")
add_library(FrameDependenciesProbe MODULE frame_dependencies_probe.cpp)
target_compile_features(FrameDependenciesProbe PRIVATE cxx_std_17)
target_include_directories(FrameDependenciesProbe PRIVATE "${MONDRIAN_OPENFX_HOST}/vendor/include")
if(MSVC)
  target_compile_options(FrameDependenciesProbe PRIVATE /EHsc /utf-8)
endif()
set_target_properties(FrameDependenciesProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${OPENFX_DEPENDENCIES_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${OPENFX_DEPENDENCIES_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${OPENFX_DEPENDENCIES_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${OPENFX_DEPENDENCIES_BINARY_DIR}")
file(MAKE_DIRECTORY "${OPENFX_DEPENDENCIES_BUNDLE_DIR}/Contents")
configure_file("${OPENFX_SOURCE_DIR}/Examples/Basic/Info.plist"
  "${OPENFX_DEPENDENCIES_BUNDLE_DIR}/Contents/Info.plist" COPYONLY)

# Independent output-only Generator fixture; existing reference targets stay intact.
set(OPENFX_GENERATOR_BUNDLE_DIR "${CMAKE_BINARY_DIR}/GeneratorProbe.ofx.bundle")
set(OPENFX_GENERATOR_BINARY_DIR "${OPENFX_GENERATOR_BUNDLE_DIR}/Contents/${OPENFX_ARCH_DIR}")
add_library(GeneratorProbe MODULE generator_probe.cpp)
target_compile_features(GeneratorProbe PRIVATE cxx_std_17)
target_link_libraries(GeneratorProbe PRIVATE Threads::Threads)
if(MSVC)
  target_compile_options(GeneratorProbe PRIVATE /utf-8)
endif()
target_include_directories(GeneratorProbe PRIVATE "${OPENFX_SOURCE_DIR}/include")
set_target_properties(GeneratorProbe PROPERTIES PREFIX "" SUFFIX ".ofx"
  LIBRARY_OUTPUT_DIRECTORY "${OPENFX_GENERATOR_BINARY_DIR}"
  LIBRARY_OUTPUT_DIRECTORY_RELEASE "${OPENFX_GENERATOR_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY "${OPENFX_GENERATOR_BINARY_DIR}"
  RUNTIME_OUTPUT_DIRECTORY_RELEASE "${OPENFX_GENERATOR_BINARY_DIR}")
file(MAKE_DIRECTORY "${OPENFX_GENERATOR_BUNDLE_DIR}/Contents")
configure_file("${OPENFX_SOURCE_DIR}/Examples/Basic/Info.plist"
  "${OPENFX_GENERATOR_BUNDLE_DIR}/Contents/Info.plist" COPYONLY)

add_library(OpenFxOpenClBuffers STATIC EXCLUDE_FROM_ALL
  "${MONDRIAN_OPENFX_HOST}/host/opencl_buffers.cpp"
  "${MONDRIAN_OPENFX_HOST}/host/opencl_gl_bridge.cpp")
target_compile_features(OpenFxOpenClBuffers PRIVATE cxx_std_17)
target_include_directories(OpenFxOpenClBuffers PRIVATE
  "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/vendor/opencl")
target_link_libraries(OpenFxOpenClBuffers PRIVATE ${CMAKE_DL_LIBS})
if(WIN32)
  target_sources(OpenFxOpenClBuffers PRIVATE "${MONDRIAN_OPENFX_HOST}/host/opencl_dx12_bridge.cpp")
  target_link_libraries(OpenFxOpenClBuffers PRIVATE opengl32 gdi32 user32 d3d11 dxgi)
endif()
foreach(target LegacyViewerOverlay FramePreparation TemporalThirdParty BytesParameters RetimerExecution
    SourceImageExecution TransitionExecution DissolveReference)
  target_link_libraries(${target} PRIVATE OpenFxOpenClBuffers OpenFxLegacyGlSurface)
endforeach()

if(APPLE)
  enable_language(OBJCXX)
  find_library(MONDRIAN_TEST_METAL_FRAMEWORK Metal REQUIRED)
  find_library(MONDRIAN_TEST_FOUNDATION_FRAMEWORK Foundation REQUIRED)
  find_library(MONDRIAN_TEST_IOSURFACE_FRAMEWORK IOSurface REQUIRED)
  find_library(MONDRIAN_TEST_COREFOUNDATION_FRAMEWORK CoreFoundation REQUIRED)
  add_library(OpenFxMetalBuffers STATIC "${MONDRIAN_OPENFX_HOST}/host/metal_buffers.mm")
  set_target_properties(OpenFxMetalBuffers PROPERTIES OBJCXX_STANDARD 17 OBJCXX_STANDARD_REQUIRED ON)
  target_compile_options(OpenFxMetalBuffers PRIVATE -fobjc-arc)
  target_link_libraries(OpenFxMetalBuffers PRIVATE
    ${MONDRIAN_TEST_METAL_FRAMEWORK} ${MONDRIAN_TEST_FOUNDATION_FRAMEWORK}
    ${MONDRIAN_TEST_IOSURFACE_FRAMEWORK} ${MONDRIAN_TEST_COREFOUNDATION_FRAMEWORK})
  add_executable(MetalFrameLifetime EXCLUDE_FROM_ALL metal_frame_lifetime.mm)
  set_target_properties(MetalFrameLifetime PROPERTIES OBJCXX_STANDARD 17 OBJCXX_STANDARD_REQUIRED ON)
  target_compile_options(MetalFrameLifetime PRIVATE -fobjc-arc)
  target_include_directories(MetalFrameLifetime PRIVATE "${MONDRIAN_OPENFX_HOST}/host")
  target_link_libraries(MetalFrameLifetime PRIVATE OpenFxMetalBuffers)
  foreach(target LegacyViewerOverlay FramePreparation TemporalThirdParty BytesParameters RetimerExecution
      SourceImageExecution TransitionExecution DissolveReference)
    target_compile_definitions(${target} PRIVATE MONDRIAN_OPENFX_METAL)
    target_link_libraries(${target} PRIVATE OpenFxMetalBuffers)
  endforeach()
endif()

option(MONDRIAN_TEST_DEVICE_DEPTH_PROBE "Build the native GPU clip-depth probe" OFF)
option(MONDRIAN_TEST_VULKAN_OPENCL_OUTPUT "Build the Vulkan/OpenFX OpenCL output test" OFF)
option(MONDRIAN_TEST_VULKAN_GL_CL_OUTPUT "Build the Vulkan/OpenGL/OpenCL output test" OFF)
if(MONDRIAN_TEST_DEVICE_DEPTH_PROBE OR MONDRIAN_TEST_VULKAN_OPENCL_OUTPUT)
  find_library(OPENFX_PROBE_OPENCL NAMES OpenCL libOpenCL.so.1 HINTS ENV CUDA_PATH PATH_SUFFIXES lib/x64 REQUIRED)
  set(OPENFX_DEVICE_DEPTH_BINARY_DIR
    "${CMAKE_BINARY_DIR}/DeviceDepthProbe.ofx.bundle/Contents/${OPENFX_ARCH_DIR}")
  add_library(DeviceDepthProbe MODULE EXCLUDE_FROM_ALL device_depth_probe.cpp)
  target_compile_features(DeviceDepthProbe PRIVATE cxx_std_17)
  target_include_directories(DeviceDepthProbe PRIVATE
    "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/vendor/opencl")
  target_link_libraries(DeviceDepthProbe PRIVATE ${OPENFX_PROBE_OPENCL})
  if(APPLE)
    set_source_files_properties(device_depth_probe.cpp PROPERTIES LANGUAGE OBJCXX)
    set_target_properties(DeviceDepthProbe PROPERTIES OBJCXX_STANDARD 17 OBJCXX_STANDARD_REQUIRED ON)
    target_compile_options(DeviceDepthProbe PRIVATE -fobjc-arc)
    target_link_libraries(DeviceDepthProbe PRIVATE
      ${MONDRIAN_TEST_METAL_FRAMEWORK} ${MONDRIAN_TEST_FOUNDATION_FRAMEWORK})
  endif()
  set_target_properties(DeviceDepthProbe PROPERTIES
    PREFIX ""
    SUFFIX ".ofx"
    LIBRARY_OUTPUT_DIRECTORY "${OPENFX_DEVICE_DEPTH_BINARY_DIR}"
    LIBRARY_OUTPUT_DIRECTORY_RELEASE "${OPENFX_DEVICE_DEPTH_BINARY_DIR}"
    RUNTIME_OUTPUT_DIRECTORY "${OPENFX_DEVICE_DEPTH_BINARY_DIR}"
    RUNTIME_OUTPUT_DIRECTORY_RELEASE "${OPENFX_DEVICE_DEPTH_BINARY_DIR}")
endif()

if(MONDRIAN_TEST_VULKAN_GL_CL_OUTPUT AND (WIN32 OR CMAKE_SYSTEM_NAME STREQUAL "Linux"))
  find_package(Vulkan REQUIRED)
  find_package(OpenGL REQUIRED)
  find_library(OPENFX_GL_CL_OPENCL NAMES OpenCL libOpenCL.so.1 HINTS ENV CUDA_PATH PATH_SUFFIXES lib/x64 REQUIRED)
  add_executable(VulkanGlClOutput EXCLUDE_FROM_ALL vulkan_gl_cl_output.cpp)
  target_compile_features(VulkanGlClOutput PRIVATE cxx_std_17)
  target_include_directories(VulkanGlClOutput PRIVATE
    "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/vendor/opencl"
    "${MONDRIAN_OPENFX_HOST}/host")
  target_link_libraries(VulkanGlClOutput PRIVATE Vulkan::Vulkan OpenGL::GL ${OPENFX_GL_CL_OPENCL})
  if(WIN32)
    target_link_libraries(VulkanGlClOutput PRIVATE user32 gdi32)
  else()
    find_package(X11 REQUIRED)
    target_link_libraries(VulkanGlClOutput PRIVATE X11::X11)
  endif()
endif()

if(MONDRIAN_TEST_VULKAN_OPENCL_OUTPUT AND (WIN32 OR CMAKE_SYSTEM_NAME STREQUAL "Linux"))
  find_package(Vulkan REQUIRED)
  add_executable(VulkanOpenClOutput EXCLUDE_FROM_ALL vulkan_opencl_output.cpp
    ${MONDRIAN_OPENFX_TEST_HOST_SOURCES} "${MONDRIAN_OPENFX_HOST}/host/render.cpp")
  target_compile_features(VulkanOpenClOutput PRIVATE cxx_std_17)
  target_compile_definitions(VulkanOpenClOutput PRIVATE NOMINMAX OFX_SUPPORTS_MULTITHREAD)
  target_include_directories(VulkanOpenClOutput PRIVATE
    "${MONDRIAN_OPENFX_HOST}/vendor/include" "${MONDRIAN_OPENFX_HOST}/vendor/host/include"
    "${MONDRIAN_OPENFX_HOST}/host")
  target_link_libraries(VulkanOpenClOutput PRIVATE OpenFxOpenClBuffers OpenFxLegacyGlSurface
    Vulkan::Vulkan Threads::Threads ${CMAKE_DL_LIBS})
  add_dependencies(VulkanOpenClOutput DeviceDepthProbe)
  if(MSVC)
    target_compile_options(VulkanOpenClOutput PRIVATE /EHsc /utf-8)
  endif()
  if(WIN32)
    target_link_libraries(VulkanOpenClOutput PRIVATE shell32)
  endif()
endif()
