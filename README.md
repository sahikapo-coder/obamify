[(try it here)](https://obamify.com/)
# obamify
revolutionary new technology that turns any image into obama

![example](example.gif)

# Video + any-image fork

This fork adds (desktop app only):
- **Video in → Obama video out**: click *obamify image or video* and pick a video. Every frame is rearranged into the target (tick *show preview* to watch it happen). The result plays right in the app with its original audio, and *save video* exports it as an MP4.
- **Save mp4**: export the morph animation as a 720p MP4 next to the existing *save gif*.
- **Only obamify part of an image**: tick *only obamify part of the image* in the settings, then drag the Obama outline drawing onto a face (pinch or use the size slider to resize). Only that spot becomes Obama, built from the pixels around it; the rest stays put. Works for videos too.
- **Any image type**: HEIC/HEIF (iPhone photos), AVIF, TIFF, BMP, RAW and more open directly, with photo rotation applied.

The Mac build (with ffmpeg bundled) is on the [mac-latest release](../../releases/tag/mac-latest).

# How to use

**Use the ui at the top of the window to control the animation, choose between saved transformations, and generate new ones.** You can change the source image and target image, and choose how they are cropped to a square (tip: if both the images are faces, try making the eyes overlap). You can also change these advanced settings:
| Setting               | Description                                                                                     |
|-----------------------|-------------------------------------------------------------------------------------------------|
| resolution            | How many cells the images will be divided into. Higher resolution will capture more high frequency details. |
| proximity importance  | How much the algorithm changes the original image to make it look like the target image. Increase this if you want a more subtle transformation. |
| algorithm             | The algorithm used to calculate the assignment of each pixel. Optimal will find the mathematically optimal solution, but is extremely slow for high resolutions. |

# Installations

Install the latest version in [releases](https://github.com/Spu7Nix/obamify/releases). Unzip and run the .exe file inside!
**Note for macOS users:**
Run 'xattr -C <path/to/app.app>' in your terminal to remove the damaged app warning. 
### Building from source

1. Install [Rust](https://www.rust-lang.org/tools/install)
2. Run `cargo run --release` in the project folder

#### Running the web version locally
1. Install [Rust](https://www.rust-lang.org/tools/install)
2. Install the required target with `rustup target add wasm32-unknown-unknown`
3. Install Trunk with `cargo install --locked trunk`
4. Run `trunk serve --release --open`

# Contributing

Please open an issue or a pull request if you have any suggestions or find any bugs :)

# How it works

magic
