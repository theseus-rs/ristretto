//! A one-request HTTP server shared by the class path and class loader tests.

use super::Result;
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_17};
use std::io::{Cursor, Write};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use zip::write::SimpleFileOptions;

/// This class exists only in the remote JAR, even on a mixed class path.
pub async fn serve_jar() -> Result<String> {
    let mut pool = ConstantPool::new();
    let class = ClassFile {
        version: JAVA_17,
        this_class: pool.add_class("fixture/Remote")?,
        super_class: pool.add_class("java/lang/Object")?,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: pool,
        ..Default::default()
    };
    let mut bytes = Vec::new();
    class.to_bytes(&mut bytes)?;
    let mut jar = zip::ZipWriter::new(Cursor::new(Vec::new()));
    jar.start_file("fixture/Remote.class", SimpleFileOptions::default())?;
    jar.write_all(&bytes)?;
    serve_response("200 OK", jar.finish()?.into_inner()).await
}

pub async fn serve_response(status: &'static str, body: Vec<u8>) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let mut lines = BufReader::new(&mut stream).lines();
        while let Some(line) = lines.next_line().await? {
            if line.is_empty() {
                break;
            }
        }
        let headers = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await?;
        stream.write_all(&body).await
    });
    Ok(format!("http://{address}/classes.jar"))
}
