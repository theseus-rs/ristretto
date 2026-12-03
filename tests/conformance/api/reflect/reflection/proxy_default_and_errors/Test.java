import java.io.IOException;
import java.lang.reflect.*;
import support.Checks;

public class Test {
    public interface Service {
        default String greet(String name) {
            return "Hello, " + name + "!";
        }
        String failUnchecked();
    }

    public static void main(String[] args) {
        Service proxy = (Service) Proxy.newProxyInstance(
            Service.class.getClassLoader(),
            new Class<?>[]{Service.class},
            (p, method, params) -> {
                if (method.isDefault()) {
                    return InvocationHandler.invokeDefault(p, method, params);
                }
                throw new IOException("undeclared-checked");
            }
        );

        Checks.assertEquals(proxy.greet("Ristretto"), "Hello, Ristretto!", "InvocationHandler.invokeDefault");
        UndeclaredThrowableException ute = Checks.assertThrows(
            UndeclaredThrowableException.class,
            proxy::failUnchecked,
            "undeclared checked exception wrapped in UTE"
        );
        Checks.assertTrue(ute.getUndeclaredThrowable() instanceof IOException, "UTE cause is IOException");

        System.out.println("API.REFLECT.PROXY_DEFAULT_AND_ERRORS passed");
    }
}
