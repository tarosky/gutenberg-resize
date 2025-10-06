use std::{cmp, convert::identity, env};

use aws_sdk_s3::Client;
use base64::{Engine, engine::general_purpose::STANDARD};
use imageflow_core::{Context, IoDirection, clients::stateless::Framewise};
use imageflow_types::{
    Build001, Color, ColorSrgb, Constraint, ConstraintMode, DecoderCommand, EncoderPreset, IoEnum,
    IoObject, JpegIDCTDownscaleHints, Node, ResponsePayload,
};
use serde::{Deserialize, Serialize};

pub mod log;

#[derive(Serialize, Debug)]
pub struct ResizeResponseImage {
    pub body_b64: String,
    size: u32,
}

#[derive(Serialize, Debug)]
pub enum ResizeResponseError {
    #[serde(rename = "INVALID_IMAGE")]
    InvalidImage,

    #[serde(rename = "INVALID_METADATA")]
    InvalidMetadata,

    #[serde(rename = "RESPONSE_TOO_LARGE")]
    ResponseTooLarge,
}

#[derive(Serialize, Debug)]
#[serde(untagged)]
pub enum ResizeResponseResult {
    Image(ResizeResponseImage),
    Error(ResizeResponseError),
}

#[derive(Serialize, Debug)]
pub struct ResizeResponse {
    pub result: ResizeResponseResult,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Deserialize, Debug)]
pub struct ResizeRequestImageData {
    pub base64: String,
}

#[derive(Deserialize, Debug)]
pub struct ResizeRequestImageSource {
    pub bucket: String,
    pub key: String,
    pub version: String,
}

#[derive(Deserialize, Debug)]
#[serde(untagged)]
pub enum ResizeRequestImage {
    Data(ResizeRequestImageData),
    Source(ResizeRequestImageSource),
}

fn error_response(err: ResizeResponseError, message: String) -> ResizeResponse {
    ResizeResponse {
        result: ResizeResponseResult::Error(err),
        message: Some(message),
    }
}

#[derive(Deserialize, Debug, Clone, Copy)]
pub enum MimeType {
    #[serde(rename = "image/jpeg")]
    JPEG,

    #[serde(rename = "image/png")]
    PNG,

    #[serde(rename = "image/webp")]
    WebP,
    // Not yet suppoorted
    //
    // #[serde(rename = "image/avif")]
    // AVIF,
}

#[derive(Deserialize, Debug)]
pub struct ResizeRequest {
    pub image: ResizeRequestImage,
    pub target: (u32, u32),
    pub mime: MimeType,
    pub quality: u8,
    pub focalarea: Option<(u32, u32, u32, u32)>,
}

#[derive(PartialEq, Debug, Clone)]
struct Size {
    width: u32,
    height: u32,
}

#[derive(Debug, Clone)]
struct Area {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl Area {
    fn right(&self) -> i32 {
        self.x + self.width as i32 - 1
    }

    fn bottom(&self) -> i32 {
        self.y + self.height as i32 - 1
    }

    fn is_in(&self, frame: &Size) -> bool {
        self.right() < frame.width as i32 && self.bottom() < frame.height as i32
    }

    fn scale(&self, numerator: u32, denominator: u32) -> Area {
        let x = self.x * numerator as i32 / denominator as i32;
        let y = self.y * numerator as i32 / denominator as i32;
        let right = self.right() * numerator as i32 / denominator as i32;
        let bottom = self.bottom() * numerator as i32 / denominator as i32;

        Area {
            x,
            y,
            width: (right - x + 1) as u32,
            height: (bottom - y + 1) as u32,
        }
    }

    fn fit_into(&self, container: &Size) -> Area {
        Area {
            x: self.x,
            y: self.y,
            width: cmp::min(self.width, container.width),
            height: cmp::min(self.height, container.height),
        }
    }
}

#[derive(PartialEq, Debug)]
struct FourSides {
    left: u32,
    right: u32,
    top: u32,
    bottom: u32,
}

impl FourSides {
    const NO_SIDES: FourSides = FourSides {
        left: 0,
        right: 0,
        top: 0,
        bottom: 0,
    };
}

const BACKGROUND_COLOR: &str = "E6E6E6FF";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const LAMBDAEDGE_MAX_RESPONSE: usize = 1024 * 1024;

fn calc_resize_to(original: &Size, target: &Size, focalarea: &Area) -> (Option<u32>, Option<u32>) {
    let too_thin = target.width * original.height < focalarea.width * target.height;
    let too_wide = original.width * target.height < target.width * focalarea.height;

    match (too_thin, too_wide) {
        (true, false) => {
            if target.height < original.height {
                (None, Some(target.height))
            } else {
                (None, None)
            }
        }
        (false, true) => {
            if target.width < original.width {
                (Some(target.width), None)
            } else {
                (None, None)
            }
        }
        (false, false) => {
            if focalarea.width <= target.width && focalarea.height <= target.height {
                (None, None)
            } else {
                let resize_width = (original.width * target.width).div_ceil(focalarea.width);
                let resize_height = (original.height * target.height).div_ceil(focalarea.height);

                let cmp = (original.width * resize_height) as i32
                    - (resize_width * original.height) as i32;
                if 0 < cmp {
                    (Some(resize_width), None)
                } else if cmp < 0 {
                    (None, Some(resize_height))
                } else {
                    (Some(resize_width), Some(resize_height))
                }
            }
        }
        (true, true) => panic!("system error"),
    }
}

fn calc_resize_scale(original: &Size, target: &Size, focalarea: &Area) -> Option<(u32, u32)> {
    match calc_resize_to(original, target, focalarea) {
        (None, None) => None,
        (None, Some(resize_height)) => Some((resize_height, original.height)),
        (Some(resize_width), None) => Some((resize_width, original.width)),
        (Some(resize_width), Some(resize_height)) => {
            assert_eq!(
                resize_width * original.height,
                original.width * resize_height
            );
            Some((resize_width, original.width))
        }
    }
}

fn distribute_margin(lower_space: u32, upper_space: u32, margin: i32) -> (i32, i32) {
    let (lower_addition, upper_addition) = if ((lower_space + upper_space) as i32) < margin {
        let remainder = margin as u32 - lower_space - upper_space;
        let q = remainder / 2;
        let m = remainder % 2;
        ((lower_space + q) as i32, (upper_space + q + m) as i32)
    } else if margin < 0 {
        let q = margin.div_euclid(2);
        let m = margin.rem_euclid(2);
        (q, q + m)
    } else if lower_space + upper_space == 0 {
        (0, 0)
    } else {
        let space = lower_space + upper_space;
        let mut lower_addition = margin as u32 * lower_space / space;
        let mut upper_addition = margin as u32 * upper_space / space;
        let remainder = margin as u32 - lower_addition - upper_addition;

        assert!(remainder < 2);

        if remainder == 1 {
            if upper_addition < upper_space {
                upper_addition += 1;
            } else {
                assert!(lower_addition < lower_space);
                lower_addition += 1;
            }
        }

        (lower_addition as i32, upper_addition as i32)
    };

    assert_eq!(margin, lower_addition + upper_addition);

    (lower_addition, upper_addition)
}

fn calc_crop(resized: &Size, target: &Size, resized_focalarea: &Area) -> Area {
    let (left_addition, right_addition) = distribute_margin(
        resized_focalarea.x as u32,
        resized.width - resized_focalarea.width - resized_focalarea.x as u32,
        target.width as i32 - resized_focalarea.width as i32,
    );
    let (top_addition, bottom_addition) = distribute_margin(
        resized_focalarea.y as u32,
        resized.height - resized_focalarea.height - resized_focalarea.y as u32,
        target.height as i32 - resized_focalarea.height as i32,
    );

    Area {
        x: resized_focalarea.x - left_addition,
        y: resized_focalarea.y - top_addition,
        width: (left_addition + resized_focalarea.width as i32 + right_addition) as u32,
        height: (top_addition + resized_focalarea.height as i32 + bottom_addition) as u32,
    }
}

fn calc_padding(resized: &Size, croparea: &Area) -> (FourSides, Area) {
    let padding = FourSides {
        left: cmp::max(0, -croparea.x) as u32,
        right: cmp::max(0, croparea.width as i32 - resized.width as i32 + croparea.x) as u32,
        top: cmp::max(0, -croparea.y) as u32,
        bottom: cmp::max(
            0,
            croparea.height as i32 - resized.height as i32 + croparea.y,
        ) as u32,
    };

    let padded = Area {
        x: croparea.x + padding.left as i32,
        y: croparea.y + padding.top as i32,
        width: croparea.width - padding.right - padding.left,
        height: croparea.height - padding.bottom - padding.top,
    };

    (padding, padded)
}

fn resize_image(
    mut context: Box<Context>,
    target: Size,
    focalarea: Option<Area>,
    mime: MimeType,
    quality: u8,
) -> Result<ResizeResponse, ResizeResponse> {
    let info = context
        .get_unscaled_rotated_image_info(0)
        .map_err(|err| error_response(ResizeResponseError::InvalidImage, err.to_string()))?;

    let original = Size {
        width: info.image_width as u32,
        height: info.image_height as u32,
    };

    let focalarea = focalarea.unwrap_or(Area {
        x: 0,
        y: 0,
        width: original.width,
        height: original.height,
    });

    if !focalarea.is_in(&original) {
        return Err(error_response(
            ResizeResponseError::InvalidMetadata,
            format!("{:?}", focalarea),
        ));
    }

    let scale = calc_resize_scale(&original, &target, &focalarea);
    let (resized, resized_focalarea) = match scale {
        None => (original.clone(), focalarea.clone()),
        Some((scale_numerator, scale_denominator)) => {
            assert!(scale_numerator < scale_denominator);
            let width = (original.width * scale_numerator).div_ceil(scale_denominator);
            let height = (original.height * scale_numerator).div_ceil(scale_denominator);

            let resized = Size { width, height };
            let resized_focalarea = focalarea
                .scale(scale_numerator, scale_denominator)
                .fit_into(&resized);

            (resized, resized_focalarea)
        }
    };

    let croparea = calc_crop(&resized, &target, &resized_focalarea);

    let (padding, padded) = calc_padding(&resized, &croparea);

    tracing::debug!(
        ?original,
        ?target,
        ?focalarea,
        ?resized_focalarea,
        ?scale,
        ?resized,
        ?croparea,
        ?padding,
        ?padded,
        "calculated"
    );

    let mut steps: Vec<Node> = Vec::with_capacity(5);

    let decoder_commands = if original == resized {
        None
    } else {
        Some(vec![DecoderCommand::JpegDownscaleHints(
            JpegIDCTDownscaleHints {
                width: resized.width as i64,
                height: resized.height as i64,
                scale_luma_spatially: None,
                gamma_correct_for_srgb_during_spatial_luma_scaling: None,
            },
        )])
    };

    // Load original image
    steps.push(Node::Decode {
        io_id: 0,
        commands: decoder_commands,
    });

    // Resize if needed
    if original != resized {
        steps.push(Node::Constrain(Constraint {
            mode: ConstraintMode::FitCrop,
            w: Some(resized.width),
            h: Some(resized.height),
            hints: None,
            gravity: None,
            canvas_color: None,
        }));
    }

    // Crop
    steps.push(Node::Region {
        x1: padded.x,
        y1: padded.y,
        x2: padded.x + padded.width as i32,
        y2: padded.y + padded.height as i32,
        background_color: Color::Transparent,
    });

    // Add padding if needed
    if padding != FourSides::NO_SIDES {
        steps.push(Node::Region {
            x1: -(padding.left as i32),
            y1: -(padding.top as i32),
            x2: (resized.width + padding.right) as i32,
            y2: (resized.height + padding.bottom) as i32,
            background_color: Color::Srgb(ColorSrgb::Hex(BACKGROUND_COLOR.to_owned())),
        });
    }

    let encoder_preset = match mime {
        MimeType::JPEG => EncoderPreset::Mozjpeg {
            quality: Some(quality),
            progressive: None,
            matte: None,
        },
        MimeType::PNG => EncoderPreset::Pngquant {
            quality: Some(quality),
            minimum_quality: None,
            speed: None,
            maximum_deflate: None,
        },
        MimeType::WebP => EncoderPreset::WebPLossy {
            quality: quality as f32,
        },
    };

    steps.push(Node::Encode {
        io_id: 1,
        preset: encoder_preset,
    });

    let response = context
        .build_1(Build001 {
            builder_config: None,
            io: vec![IoObject {
                io_id: 1,
                direction: IoDirection::Out,
                io: IoEnum::OutputBuffer,
            }],
            framewise: Framewise::Steps(steps),
        })
        .map_err(|err| error_response(ResizeResponseError::InvalidImage, err.to_string()))?;

    let ResponsePayload::BuildResult(result) = response else {
        panic!("incorrect imageflow response");
    };
    tracing::debug!(?result.performance, "performance");

    assert_eq!(result.encodes[0].w as u32, target.width);
    assert_eq!(result.encodes[0].h as u32, target.height);

    let bytes = context
        .get_output_buffer_slice(1)
        .map_err(|err| error_response(ResizeResponseError::InvalidImage, err.to_string()))?;

    if LAMBDAEDGE_MAX_RESPONSE < bytes.len() {
        return Err(error_response(
            ResizeResponseError::ResponseTooLarge,
            format!("length: {}", bytes.len()),
        ));
    }

    Ok(ResizeResponse {
        result: ResizeResponseResult::Image(ResizeResponseImage {
            body_b64: STANDARD.encode(bytes),
            size: bytes.len() as u32,
        }),
        message: None,
    })
}

async fn do_resize(request: &ResizeRequest, s3: Client) -> Result<ResizeResponse, ResizeResponse> {
    let mut context = Context::create().expect("context should be created");

    let image = match &request.image {
        ResizeRequestImage::Data(image) => STANDARD
            .decode(&image.base64)
            .map_err(|err| error_response(ResizeResponseError::InvalidImage, err.to_string()))?,
        ResizeRequestImage::Source(image) => {
            let image = s3
                .get_object()
                .bucket(image.bucket.clone())
                .key(image.key.clone())
                .version_id(image.version.clone())
                .send()
                .await
                .map_err(|err| {
                    error_response(ResizeResponseError::InvalidImage, err.to_string())
                })?;

            image
                .body
                .collect()
                .await
                .expect("body should be read")
                .to_vec()
        }
    };

    context
        .add_input_vector(0, image)
        .map_err(|err| error_response(ResizeResponseError::InvalidImage, err.to_string()))?;

    resize_image(
        context,
        Size {
            width: request.target.0,
            height: request.target.1,
        },
        request.focalarea.map(|(x, y, width, height)| Area {
            x: x as i32,
            y: y as i32,
            width,
            height,
        }),
        request.mime,
        request.quality,
    )
}

pub async fn resize(request: &ResizeRequest, s3: Client) -> ResizeResponse {
    let response = do_resize(request, s3).await;
    if let Err(ref response) = response {
        if let Some(error) = response.message.as_deref() {
            tracing::error!(%error);
        }
    }

    response.unwrap_or_else(identity)
}
