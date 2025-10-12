use aws_config::BehaviorVersion;
use aws_sdk_s3::Client;
use gutenberg_resize::{ResizeRequest, ResizeResponse, log};
use lambda_runtime::{Error, LambdaEvent, Runtime, tracing};

pub(crate) async fn function_handler(
    event: LambdaEvent<ResizeRequest>,
    s3: Client,
) -> Result<ResizeResponse, Error> {
    // Extract some useful information from the request
    let payload = event.payload;
    tracing::debug!(?payload, "request");

    let response = gutenberg_resize::resize(&payload, s3).await;

    Ok(response)
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let _guard = log::setup_log();

    let sdk_config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let s3 = Client::new(&sdk_config);

    Runtime::new(lambda_runtime::service_fn(|event| async {
        function_handler(event, s3.clone()).await
    }))
    .run()
    .await
}
