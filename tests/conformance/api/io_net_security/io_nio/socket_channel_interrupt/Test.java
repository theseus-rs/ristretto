import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.ClosedByInterruptException;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;
import support.Checks;

public class Test {
    private static void interruptRead(boolean scatter) throws Exception {
        try (ServerSocketChannel server = ServerSocketChannel.open()) {
            server.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            try (SocketChannel reader = SocketChannel.open(server.getLocalAddress());
                 SocketChannel peer = server.accept()) {
                CountDownLatch enteringRead = new CountDownLatch(1);
                AtomicReference<Throwable> failure = new AtomicReference<>();
                ByteBuffer first = ByteBuffer.allocate(4);
                ByteBuffer second = ByteBuffer.allocateDirect(4);
                first.position(1);
                second.position(2);
                Thread worker = new Thread(() -> {
                    try {
                        enteringRead.countDown();
                        if (scatter) {
                            reader.read(new ByteBuffer[]{first, second});
                        } else {
                            reader.read(first);
                        }
                        throw new AssertionError("read completed without an interrupt");
                    } catch (ClosedByInterruptException expected) {
                        if (!Thread.currentThread().isInterrupted()) {
                            failure.set(new AssertionError("lost interrupt status"));
                        }
                    } catch (Throwable unexpected) {
                        failure.set(unexpected);
                    }
                });
                worker.setDaemon(true);
                worker.start();
                Checks.assertTrue(enteringRead.await(10, TimeUnit.SECONDS), "reader started");
                worker.interrupt();
                worker.join(10000);
                Checks.assertTrue(!worker.isAlive(), "interrupt woke blocked reader");
                if (failure.get() != null) throw new AssertionError(failure.get());
                Checks.assertTrue(!reader.isOpen(), "interrupt closed channel");
                Checks.assertEquals(1, first.position(), "first buffer position");
                Checks.assertEquals(2, second.position(), "second buffer position");
            }
        }
    }

    public static void main(String[] args) throws Exception {
        interruptRead(false);
        interruptRead(true);
        System.out.println("interrupted socket channel reads passed");
    }
}
