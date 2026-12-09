import java.net.ServerSocket;
import java.rmi.Remote;
import java.rmi.RemoteException;
import java.rmi.registry.LocateRegistry;
import java.rmi.registry.Registry;
import java.rmi.server.UnicastRemoteObject;
import java.util.Hashtable;
import javax.naming.Context;
import javax.naming.InitialContext;

public class Test {
    public interface Greeter extends Remote {
        String greet(String name) throws RemoteException;
    }

    static final class GreeterImpl implements Greeter {
        @Override
        public String greet(String name) {
            return "hello," + name;
        }
    }

    public static void main(String[] args) throws Exception {
        System.setProperty("java.rmi.server.hostname", "127.0.0.1");
        int port;
        try (ServerSocket ss = new ServerSocket(0)) {
            port = ss.getLocalPort();
        }
        GreeterImpl impl = new GreeterImpl();
        Greeter stub = (Greeter) UnicastRemoteObject.exportObject(impl, 0);
        Registry reg = LocateRegistry.createRegistry(port);
        Hashtable<String, String> env = new Hashtable<>();
        env.put(Context.INITIAL_CONTEXT_FACTORY, "com.sun.jndi.rmi.registry.RegistryContextFactory");
        env.put(Context.PROVIDER_URL, "rmi://127.0.0.1:" + port);
        Context ctx = new InitialContext(env);
        try {
            ctx.rebind("greeter", stub);
            Greeter lookedUp = (Greeter) ctx.lookup("greeter");
            System.out.println("GREET:" + lookedUp.greet("rmi"));
        } finally {
            try {
                ctx.unbind("greeter");
            } catch (Exception ignored) {
            }
            try {
                ctx.close();
            } catch (Exception ignored) {
            }
            try {
                UnicastRemoteObject.unexportObject(impl, true);
            } catch (Exception ignored) {
            }
            try {
                UnicastRemoteObject.unexportObject(reg, true);
            } catch (Exception ignored) {
            }
        }
    }
}
