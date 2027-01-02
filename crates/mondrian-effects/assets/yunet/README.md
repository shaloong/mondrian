# Offline face detection

YuNet (March 2023) is distributed under the [MIT license](../../../../LICENSES/YUNET-MIT.txt), copyright 2020 Shiqi Yu. Include that notice with redistributed binaries and model data. The release workflow copies the LICENSES directory.

[Model and license declaration](https://github.com/opencv/opencv_zoo/tree/48b10fa505aeb51fbd127fc60a5c660040e823b7/models/face_detection_yunet) · [original ONNX](https://media.githubusercontent.com/media/opencv/opencv_zoo/48b10fa505aeb51fbd127fc60a5c660040e823b7/models/face_detection_yunet/face_detection_yunet_2023mar.onnx)

| File | SHA-256 |
| --- | --- |
| face_detection_yunet_2023mar.onnx | 8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4 |
| 2023mar.f32le | 2d39b53adb120649f98bcab27799633eeedc24569dcc4cfbff87b4b84a0bcd80 |

Run `python pack.py path/to/face_detection_yunet_2023mar.onnx` to reproduce the little-endian coefficient file. The standard-library packer checks the exact source digest before reading any graph fields. It transposes filters to HWC order, combines the classification, objectness and box heads, pads channels for vector loads and drops the unused landmark branch. The application embeds the result. Builds, tests and rendering require no model download or Python runtime.

The detection adapter uses BGR values in sRGB, aspect-preserving fitting within 256 pixels per side, padding to multiples of 32, a confidence threshold of 0.70 and non-maximum suppression at 0.30 IoU. It returns at most eight rectangles in source pixels. Faces that are small, heavily occluded or poorly exposed can be missed. Detections exist only during the current evaluation. Model changes require a fresh authoring key, digest, lowering implementation and CPU/device fixtures.

Reference: Wu, Wei, et al. [YuNet: A tiny millisecond-level face detector](https://link.springer.com/article/10.1007/s11633-023-1423-y).

The test-only `astronaut.png` is an unmodified public-domain NASA photograph of Eileen Collins from [scikit-image](https://scikit-image.org/docs/stable/api/skimage.data.html#skimage.data.astronaut). It is excluded from application binaries.
