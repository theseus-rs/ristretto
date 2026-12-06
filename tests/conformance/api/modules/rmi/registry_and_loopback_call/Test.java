import java.rmi.Remote;
import java.rmi.RemoteException;
import java.rmi.registry.LocateRegistry;
import java.rmi.registry.Registry;
import java.rmi.server.UnicastRemoteObject;

public class Test {
    public interface Calculator extends Remote {
        int multiply(int a, int b) throws RemoteException;
        void fail() throws RemoteException;
    }

    static final class CalculatorImpl implements Calculator {
        @Override
        public int multiply(int a, int b) {
            return a * b;
        }
        @Override
        public void fail() {
            throw new IllegalArgumentException("remote-iae");
        }
    }

    public static void main(String[] args) throws Exception {
        System.setProperty("java.rmi.server.hostname", "127.0.0.1");
        CalculatorImpl impl = new CalculatorImpl();
        Calculator stub = (Calculator) UnicastRemoteObject.exportObject(impl, 0);
        Registry reg = null;
        try {
            int port = 0;
            try (java.net.ServerSocket ss = new java.net.ServerSocket(0)) {
                port = ss.getLocalPort();
            }
            reg = LocateRegistry.createRegistry(port);
            reg.rebind("calc", stub);
            Registry clientReg = LocateRegistry.getRegistry("127.0.0.1", port);
            Calculator remote = (Calculator) clientReg.lookup("calc");
            System.out.println("MUL:" + remote.multiply(6, 7));
            try {
                remote.fail();
                System.out.println("FAIL:UNEXPECTED_OK");
            } catch (IllegalArgumentException e) {
                System.out.println("FAIL:" + e.getMessage());
            }
        } finally {
            try { UnicastRemoteObject.unexportObject(impl, true); } catch (Exception ignored) {}
            if (reg != null) {
                try { UnicastRemoteObject.unexportObject(reg, true); } catch (Exception ignored) {}
            }
        }
    }
}
