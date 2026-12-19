package javax.jnlp;

public final class ServiceManager {
    private static volatile ServiceManagerStub stub;

    private ServiceManager() {}

    public static synchronized void setServiceManagerStub(ServiceManagerStub newStub) {
        if (stub == null) {
            stub = newStub;
        }
    }

    public static Object lookup(String name) throws UnavailableServiceException {
        ServiceManagerStub s = stub;
        if (s == null) {
            throw new UnavailableServiceException("uninitialized");
        }
        return s.lookup(name);
    }

    public static String[] getServiceNames() {
        ServiceManagerStub s = stub;
        if (s == null) {
            return new String[0];
        }
        return s.getServiceNames();
    }
}
