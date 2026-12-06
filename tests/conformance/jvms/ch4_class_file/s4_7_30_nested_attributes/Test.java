import java.lang.annotation.*;
import java.lang.reflect.*;
import java.util.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.RECORD_COMPONENT)
    public @interface Component { int value(); }
    @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE)
    public @interface Element { String value(); }
    @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.METHOD)
    public @interface Accessor { String value(); }

    public record Pair<T>(T first, @Component(7) @Accessor("items") List<@Element("nested") T> rest) {}
    public static void main(String[] args) throws Exception {
        RecordComponent[] comps = Pair.class.getRecordComponents();
        if (comps.length != 2 || !"first".equals(comps[0].getName()) || !"rest".equals(comps[1].getName())) {
            throw new AssertionError("record components");
        }
        if (!(comps[1].getGenericType() instanceof ParameterizedType)) {
            throw new AssertionError("record component generic signature missing");
        }
        if (comps[0].getAnnotation(Component.class) != null
                || comps[1].getAnnotation(Component.class).value() != 7) throw new AssertionError("component annotation");
        AnnotatedParameterizedType list = (AnnotatedParameterizedType) comps[1].getAnnotatedType();
        AnnotatedType item = list.getAnnotatedActualTypeArguments()[0];
        if (!"nested".equals(item.getAnnotation(Element.class).value())
                || !item.getType().equals(Pair.class.getTypeParameters()[0])) throw new AssertionError("annotated argument");
        Method accessor = comps[1].getAccessor();
        Pair<String> pair = new Pair<>("first", List.of("second"));
        if (!"items".equals(accessor.getAnnotation(Accessor.class).value())
                || !comps[1].getGenericType().equals(accessor.getGenericReturnType())
                || accessor.invoke(pair) != pair.rest()) throw new AssertionError("record accessor");
        System.out.println("JVMS.4.7.30.NESTED_ATTRIBUTES passed");
    }
}
