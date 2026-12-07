import java.net.DatagramSocket;
import java.net.SocketException;

public class Test {
    private static String check(Runnable r) {
        try {
            r.run();
            return "OK";
        } catch (Throwable t) {
            return t.getClass().getSimpleName();
        }
    }

    public static void main(String[] args) throws Exception {
        try (DatagramSocket sock = new DatagramSocket(0)) {
            System.out.println("RCV_ZERO:" + check(() -> {
                try { sock.setReceiveBufferSize(0); } catch (SocketException e) { throw new RuntimeException(e); }
            }));
            System.out.println("RCV_NEG:" + check(() -> {
                try { sock.setReceiveBufferSize(-1); } catch (SocketException e) { throw new RuntimeException(e); }
            }));
            System.out.println("SND_ZERO:" + check(() -> {
                try { sock.setSendBufferSize(0); } catch (SocketException e) { throw new RuntimeException(e); }
            }));
            System.out.println("SND_NEG:" + check(() -> {
                try { sock.setSendBufferSize(-1); } catch (SocketException e) { throw new RuntimeException(e); }
            }));
            sock.setReceiveBufferSize(16384);
            sock.setSendBufferSize(16384);
            System.out.println("POS_OK:" + (sock.getReceiveBufferSize() > 0 && sock.getSendBufferSize() > 0));
        }

        DatagramSocket closed = new DatagramSocket(0);
        closed.close();
        try {
            closed.setReceiveBufferSize(8192);
            System.out.println("CLOSED_RCV:OK");
        } catch (SocketException e) {
            System.out.println("CLOSED_RCV:SocketException");
        } catch (Throwable t) {
            System.out.println("CLOSED_RCV:" + t.getClass().getSimpleName());
        }
    }
}
