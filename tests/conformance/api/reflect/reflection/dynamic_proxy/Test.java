import java.io.IOException;
import java.lang.reflect.*;
public class Test {
    interface Svc { String echo(String s); void boom(); }
    public static void main(String[] args) {
        InvocationHandler h = new InvocationHandler() {
            public Object invoke(Object proxy, Method method, Object[] a) throws Throwable {
                if ("echo".equals(method.getName())) return "re:" + a[0];
                if ("boom".equals(method.getName())) throw new IOException("undeclared");
                if ("toString".equals(method.getName())) return "MyProxy";
                return null;
            }
        };
        Svc svc = (Svc) Proxy.newProxyInstance(Test.class.getClassLoader(), new Class<?>[]{Svc.class}, h);
        if (!Proxy.isProxyClass(svc.getClass()) || Proxy.getInvocationHandler(svc) != h) throw new AssertionError("proxy meta");
        if (!"re:ok".equals(svc.echo("ok")) || !"MyProxy".equals(svc.toString())) throw new AssertionError("proxy call");
        try { svc.boom(); throw new AssertionError("expected UndeclaredThrowableException"); }
        catch (UndeclaredThrowableException e) {
            if (!(e.getCause() instanceof IOException)) throw new AssertionError(e.getCause());
        }
        System.out.println("API.REFLECT.DYNAMIC_PROXY passed");
    }
}
