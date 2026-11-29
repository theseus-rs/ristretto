package support;

import java.util.HashMap;
import java.util.Map;

/**
 * Java 8-compatible in-memory ClassLoader for conformance tests.
 * Supports both parent-first (default) and child-first loading modes.
 */
public class MemoryLoader extends ClassLoader {
    private final Map<String, byte[]> definitions = new HashMap<>();
    private final boolean childFirst;

    public MemoryLoader() {
        this(MemoryLoader.class.getClassLoader(), false);
    }

    public MemoryLoader(ClassLoader parent) {
        this(parent, false);
    }

    public MemoryLoader(ClassLoader parent, boolean childFirst) {
        super(parent);
        this.childFirst = childFirst;
    }

    public MemoryLoader put(String binaryName, byte[] bytes) {
        definitions.put(binaryName, bytes);
        return this;
    }

    public Class<?> define(String binaryName, byte[] bytes) {
        return defineClass(binaryName, bytes, 0, bytes.length);
    }

    public Class<?> define(byte[] bytes) {
        return defineClass(null, bytes, 0, bytes.length);
    }

    public void resolve(Class<?> c) {
        resolveClass(c);
    }

    @Override
    protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
        if (childFirst && definitions.containsKey(name)) {
            Class<?> c = findLoadedClass(name);
            if (c == null) {
                byte[] bytes = definitions.get(name);
                c = defineClass(name, bytes, 0, bytes.length);
            }
            if (resolve) {
                resolveClass(c);
            }
            return c;
        }
        return super.loadClass(name, resolve);
    }

    @Override
    protected Class<?> findClass(String name) throws ClassNotFoundException {
        byte[] bytes = definitions.get(name);
        if (bytes == null) {
            throw new ClassNotFoundException(name);
        }
        return defineClass(name, bytes, 0, bytes.length);
    }
}
