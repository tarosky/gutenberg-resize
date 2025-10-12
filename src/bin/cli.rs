use std::{
    fs::{self, File},
    io::Write,
};

use aws_config::BehaviorVersion;
use aws_sdk_s3::Client;
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::Parser;
use gutenberg_resize::{
    MimeType, ResizeRequest, ResizeRequestImage, ResizeRequestImageData, ResizeRequestImageSource,
    ResizeResponseResult, log,
};

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    #[arg(long)]
    image_path: Option<String>,

    #[arg(long)]
    image_bucket: Option<String>,

    #[arg(long)]
    image_key: Option<String>,

    #[arg(long)]
    image_version: Option<String>,

    #[arg(long)]
    target: String,

    #[arg(long)]
    mime: String,

    #[arg(long)]
    quality: u8,

    #[arg(long)]
    focalarea: Option<String>,
}

#[tokio::main]
async fn main() {
    let _guard = log::setup_log();

    let args = Args::parse();

    let target = args.target.split("x");
    let target: Vec<&str> = target.collect();
    if target.len() != 2 {
        panic!("Invalid target argument");
    }
    let target: (u32, u32) = (target[0].parse().unwrap(), target[1].parse().unwrap());

    let mime = if args.mime == "image/jpeg" {
        MimeType::JPEG
    } else if args.mime == "image/png" {
        MimeType::PNG
    } else if args.mime == "image/webp" {
        MimeType::WebP
    } else {
        panic!("Invalid mime argument");
    };

    let focalarea: Option<(u32, u32, u32, u32)> = args.focalarea.map(|fa| {
        let fa: Vec<&str> = fa.split(",").collect();
        (
            fa[0].parse().unwrap(),
            fa[1].parse().unwrap(),
            fa[2].parse().unwrap(),
            fa[3].parse().unwrap(),
        )
    });

    let image = match args.image_path {
        Some(image_path) => {
            let image = fs::read(image_path).unwrap();
            let image = STANDARD.encode(image);
            ResizeRequestImage::Data(ResizeRequestImageData { base64: image })
        }
        None => ResizeRequestImage::Source(ResizeRequestImageSource {
            bucket: args.image_bucket.unwrap(),
            key: args.image_key.unwrap(),
            version: args.image_version.unwrap(),
        }),
    };

    let request = ResizeRequest {
        image,
        target,
        mime,
        quality: args.quality,
        focalarea,
    };

    let sdk_config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let s3 = Client::new(&sdk_config);

    let response = gutenberg_resize::resize(&request, s3).await;

    match response.result {
        ResizeResponseResult::Image(resize_response_image) => {
            let ext = match mime {
                MimeType::JPEG => ".jpg",
                MimeType::PNG => ".png",
                MimeType::WebP => ".webp",
            };
            let mut file = File::create(format!("work/result{}", ext)).unwrap();
            let bytes = STANDARD.decode(resize_response_image.body_b64).unwrap();
            file.write(bytes.as_ref()).unwrap();
        }
        ResizeResponseResult::Error(resize_response_error) => {
            println!("{:?}", resize_response_error)
        }
    }

    if let Some(message) = response.message {
        println!("message: {:?}", message);
    }
}
