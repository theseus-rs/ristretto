#![cfg(not(target_family = "wasm"))]

#[path = "utilities/jar.rs"]
mod jar;

use reqwest::Client;
use std::error::Error;
use std::time::Duration;

async fn download_jar(url: &str) -> Result<Vec<u8>, reqwest::Error> {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(120))
        .build()?;
    let mut retries = 0;
    loop {
        let result = async {
            client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await
        }
        .await;
        match result {
            Ok(bytes) => return Ok(bytes.to_vec()),
            Err(error) => {
                let transient = error.is_connect()
                    || error.is_timeout()
                    || error.is_body()
                    || error.status().is_some_and(|status| {
                        status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS
                    });
                if !transient || retries == 2 {
                    return Err(error);
                }
                // CI runners can briefly lose DNS or connections to Maven Central.
                // Retry only the download; malformed class files must still fail immediately.
                retries += 1;
                tokio::time::sleep(Duration::from_secs(retries)).await;
            }
        }
    }
}

async fn verify_jar(url: &str) -> Result<(), Box<dyn Error>> {
    let jar_bytes = download_jar(url).await?;
    jar::verify(jar_bytes)?;
    Ok(())
}

#[tokio::test]
async fn test_apache_httpclient() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/apache/httpcomponents/client5/httpclient5/5.3.1/httpclient5-5.3.1.jar").await
}

#[tokio::test]
async fn test_aws_mysql() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/software/aws/rds/aws-mysql-jdbc/1.1.15/aws-mysql-jdbc-1.1.15.jar").await
}

#[tokio::test]
async fn test_cassandra() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/apache/cassandra/cassandra-all/4.1.5/cassandra-all-4.1.5.jar").await
}

#[tokio::test]
async fn test_clojure() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/clojure/clojure/1.11.3/clojure-1.11.3.jar").await
}

#[tokio::test]
async fn test_commons_io() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/commons-io/commons-io/2.16.1/commons-io-2.16.1.jar")
        .await
}

#[tokio::test]
async fn test_commons_lang() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/apache/commons/commons-lang3/3.14.0/commons-lang3-3.14.0.jar").await
}

#[tokio::test]
async fn test_derby() -> Result<(), Box<dyn Error>> {
    verify_jar(
        "https://repo1.maven.org/maven2/org/apache/derby/derby/10.17.1.0/derby-10.17.1.0.jar",
    )
    .await
}

#[tokio::test]
async fn test_gson() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/com/google/code/gson/gson/2.11.0/gson-2.11.0.jar")
        .await
}

#[tokio::test]
async fn test_jakarta_servlet() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/jakarta/servlet/jakarta.servlet-api/6.1.0/jakarta.servlet-api-6.1.0.jar").await
}

#[tokio::test]
async fn test_jackson_databind() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/com/fasterxml/jackson/core/jackson-databind/2.17.1/jackson-databind-2.17.1.jar").await
}

#[tokio::test]
async fn test_jtds() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/net/sourceforge/jtds/jtds/1.2.2/jtds-1.2.2.jar")
        .await
}

#[tokio::test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "asserts the exact malformed metadata in this fixture"
)]
async fn test_jtds_rejects_invalid_anonymous_inner_metadata() -> Result<(), Box<dyn Error>> {
    use ristretto_classfile::JAVA_7;
    use ristretto_classfile::verifiers::VerifyError;
    // jTDS 1.3.1 records JDK 7u21 in its manifest; these class files use version 51.0.
    // Their InnerClasses entries for the synthetic SharedSocket$1 have
    // inner_name_index == 0 but a nonzero outer_class_info_index. This matches
    // javac bug JDK-8034854, fixed in JDK 8u20. Java 7's JVMS 4.7.6 already
    // required the outer index to be zero in this case, so these files violate
    // the specification even though HotSpot loads them.
    // https://bugs.openjdk.org/browse/JDK-8034854
    // https://www.oracle.com/java/technologies/javase/8u20-bugfixes.html
    // https://docs.oracle.com/javase/specs/jvms/se7/html/jvms-4.html#jvms-4.7.6
    let malformed = [
        "net/sourceforge/jtds/jdbc/SharedSocket$1.class",
        "net/sourceforge/jtds/jdbc/SharedSocket$VirtualSocket.class",
        "net/sourceforge/jtds/jdbc/SharedSocket.class",
    ];
    let bytes = download_jar(
        "https://repo1.maven.org/maven2/net/sourceforge/jtds/jtds/1.3.1/jtds-1.3.1.jar",
    )
    .await?;
    let mut rejected = 0;
    jar::verify_with(bytes, |name, class_file| {
        let result = class_file.verify();
        if malformed.contains(&name) {
            assert_eq!(class_file.version.major(), JAVA_7.major());
            assert_eq!(
                result,
                Err(ristretto_classfile::Error::VerificationError(
                    VerifyError::VerificationError {
                        context: "InnerClasses Attribute".to_string(),
                        message: "Anonymous inner class must have zero outer class index"
                            .to_string(),
                    }
                ))
            );
            rejected += 1;
            Ok(())
        } else {
            result
        }
    })?;
    assert_eq!(rejected, malformed.len());
    Ok(())
}

#[tokio::test]
async fn test_junit() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/junit/jupiter/junit-jupiter-api/5.10.2/junit-jupiter-api-5.10.2.jar").await
}

#[tokio::test]
async fn test_kotlin() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/jetbrains/kotlin/kotlin-stdlib/2.0.0/kotlin-stdlib-2.0.0.jar").await
}

#[tokio::test]
async fn test_log4j() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/apache/logging/log4j/log4j-core/2.23.1/log4j-core-2.23.1.jar").await
}

#[tokio::test]
async fn test_lombok() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/projectlombok/lombok/1.18.32/lombok-1.18.32.jar")
        .await
}

#[tokio::test]
async fn test_h2() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/com/h2database/h2/2.3.232/h2-2.3.232.jar").await
}

#[tokio::test]
async fn test_mariadb() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/mariadb/jdbc/mariadb-java-client/3.4.0/mariadb-java-client-3.4.0.jar").await
}

#[tokio::test]
async fn test_mockito() -> Result<(), Box<dyn Error>> {
    verify_jar(
        "https://repo1.maven.org/maven2/org/mockito/mockito-core/5.12.0/mockito-core-5.12.0.jar",
    )
    .await
}

#[tokio::test]
async fn test_mysql() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/com/mysql/mysql-connector-j/8.4.0/mysql-connector-j-8.4.0.jar").await
}

#[tokio::test]
async fn test_ojdbc() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/com/oracle/database/jdbc/ojdbc11/23.4.0.24.05/ojdbc11-23.4.0.24.05.jar").await
}

#[tokio::test]
async fn test_postgresql() -> Result<(), Box<dyn Error>> {
    verify_jar(
        "https://repo1.maven.org/maven2/org/postgresql/postgresql/42.7.3/postgresql-42.7.3.jar",
    )
    .await
}

#[tokio::test]
async fn test_scala3() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/scala-lang/scala3-library_3/3.4.2/scala3-library_3-3.4.2.jar").await
}

#[tokio::test]
async fn test_slf4j() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/slf4j/slf4j-api/2.0.13/slf4j-api-2.0.13.jar")
        .await
}

#[tokio::test]
async fn test_snowflake() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/net/snowflake/snowflake-jdbc/3.16.1/snowflake-jdbc-3.16.1.jar").await
}

#[tokio::test]
async fn test_spring_boot() -> Result<(), Box<dyn Error>> {
    verify_jar("https://repo1.maven.org/maven2/org/springframework/boot/spring-boot/3.3.0/spring-boot-3.3.0.jar").await
}

#[tokio::test]
async fn test_sqlite() -> Result<(), Box<dyn Error>> {
    verify_jar(
        "https://repo1.maven.org/maven2/org/xerial/sqlite-jdbc/3.46.0.0/sqlite-jdbc-3.46.0.0.jar",
    )
    .await
}
