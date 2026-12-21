use std::error::Error;
use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

#[tokio::test]
async fn exchanges_data_over_tcp() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;

    timeout(Duration::from_secs(10), async {
        tokio::try_join!(
            async {
                let (mut stream, _) = listener.accept().await?;
                let mut request = [0; 4];

                stream.read_exact(&mut request).await?;
                assert_eq!(&request, b"ping");
                stream.write_all(b"pong").await?;

                Ok::<_, std::io::Error>(())
            },
            async {
                let mut stream = TcpStream::connect(address).await?;
                let mut response = [0; 4];

                stream.write_all(b"ping").await?;
                stream.read_exact(&mut response).await?;
                assert_eq!(&response, b"pong");

                Ok::<_, std::io::Error>(())
            }
        )
    })
    .await??;

    Ok(())
}
