#![cfg(not(target_family = "wasm"))]

#[path = "utilities/jar.rs"]
mod jar;

use flate2::read::GzDecoder;
use reqwest::Client;
use std::error::Error;
use std::io::{Error as IoError, ErrorKind, Read};
use tar::Archive;

#[tokio::test]
#[ignore = "requires downloading a Java 8 runtime"]
async fn verify() -> Result<(), Box<dyn Error>> {
    let url = "https://corretto.aws/downloads/latest/amazon-corretto-8-x64-linux-jdk.tar.gz";
    let client = Client::new();
    let archive = client.get(url).send().await?.bytes().await?.to_vec();
    let jar_bytes = get_runtime_jar(&archive)?;

    jar::verify(jar_bytes)?;

    Ok(())
}

fn get_runtime_jar(archive: &[u8]) -> std::io::Result<Vec<u8>> {
    let tar = GzDecoder::new(archive);
    let mut archive = Archive::new(tar);
    let file_name = "rt.jar";
    let mut runtime_jar = Err(IoError::new(
        ErrorKind::NotFound,
        format!("{file_name} not found in the archive"),
    ));

    for file in archive.entries()? {
        let mut file = file?;
        if file.path()?.ends_with(file_name) {
            let mut jar_bytes = Vec::new();
            file.read_to_end(&mut jar_bytes)?;
            runtime_jar = Ok(jar_bytes);
            break;
        }
    }

    runtime_jar
}
