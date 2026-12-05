import java.nio.ByteBuffer;
import java.nio.channels.CancelledKeyException;
import java.nio.channels.Pipe;
import java.nio.channels.SelectionKey;
import java.nio.channels.Selector;
import support.Checks;

public class Test {
    private static void awaitReadable(Selector selector, SelectionKey key) throws Exception {
        long start = System.nanoTime();
        while (!selector.selectedKeys().contains(key) && System.nanoTime() - start < 5_000_000_000L) {
            selector.select(100);
        }
        Checks.assertTrue(selector.selectedKeys().remove(key), "selection returned the registered key");
        Checks.assertTrue(key.isReadable(), "ready for reading");
    }

    public static void main(String[] args) throws Exception {
        Pipe pipe = Pipe.open();
        try (Selector selector = Selector.open();
             Pipe.SourceChannel source = pipe.source();
             Pipe.SinkChannel sink = pipe.sink()) {
            source.configureBlocking(false);
            SelectionKey key = source.register(selector, 0);
            sink.write(ByteBuffer.wrap(new byte[] {42}));
            Checks.assertEquals(0, selector.selectNow(), "no interest in pending data");

            key.interestOps(SelectionKey.OP_READ);
            awaitReadable(selector, key);
            key.interestOps(0);
            Checks.assertEquals(0, selector.selectNow(), "disabled read interest");
            key.cancel();
            selector.selectNow();
            Checks.assertFalse(selector.keys().contains(key), "cancelled key removed");
            Checks.assertThrows(CancelledKeyException.class, () -> key.interestOps(), "cancelled key");

            SelectionKey next = source.register(selector, SelectionKey.OP_READ);
            awaitReadable(selector, next);
            ByteBuffer data = ByteBuffer.allocate(1);
            Checks.assertEquals(1, source.read(data), "pending byte survived re-registration");
            Checks.assertEquals(42, data.get(0), "pipe payload");
            Checks.assertEquals(0, selector.selectNow(), "drained pipe");
        }
        System.out.println("selector interest changes passed");
    }
}
