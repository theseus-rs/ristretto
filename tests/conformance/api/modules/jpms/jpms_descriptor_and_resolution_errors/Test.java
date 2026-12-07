import java.lang.module.Configuration;
import java.lang.module.ModuleDescriptor;
import java.lang.module.ModuleFinder;
import java.lang.module.ModuleReference;
import java.lang.module.ResolutionException;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Optional;
import java.util.Set;

public class Test {
    static ModuleFinder ofDescriptors(ModuleDescriptor... descriptors) {
        Map<String, ModuleReference> map = new HashMap<>();
        for (ModuleDescriptor md : descriptors) {
            map.put(md.name(), new ModuleReference(md, null) {
                @Override
                public java.lang.module.ModuleReader open() {
                    throw new UnsupportedOperationException();
                }
            });
        }
        return new ModuleFinder() {
            @Override public Optional<ModuleReference> find(String name) { return Optional.ofNullable(map.get(name)); }
            @Override public Set<ModuleReference> findAll() { return new HashSet<>(map.values()); }
        };
    }

    public static void main(String[] args) {
        ModuleDescriptor d1 = ModuleDescriptor.newModule("mod.a")
                .version("1.0")
                .exports("pkg.a")
                .build();
        ModuleDescriptor d2 = ModuleDescriptor.newModule("mod.a")
                .version("1.0")
                .exports("pkg.a")
                .build();
        System.out.println("DESC_EQ:" + d1.equals(d2) + "|HASH_EQ:" + (d1.hashCode() == d2.hashCode()));

        // Cyclic requires must fail with ResolutionException.
        ModuleDescriptor cyc1 = ModuleDescriptor.newModule("cyc.a").requires("cyc.b").build();
        ModuleDescriptor cyc2 = ModuleDescriptor.newModule("cyc.b").requires("cyc.a").build();
        try {
            ModuleLayer.boot().configuration().resolve(ofDescriptors(cyc1, cyc2), ModuleFinder.of(), Collections.singleton("cyc.a"));
            System.out.println("CYCLE:UNEXPECTED_OK");
        } catch (ResolutionException e) {
            System.out.println("CYCLE:ResolutionException");
        }

        // Split package across two required modules must fail with ResolutionException.
        ModuleDescriptor sp1 = ModuleDescriptor.newModule("sp.a").exports("shared.pkg").build();
        ModuleDescriptor sp2 = ModuleDescriptor.newModule("sp.b").exports("shared.pkg").build();
        ModuleDescriptor app = ModuleDescriptor.newModule("sp.app").requires("sp.a").requires("sp.b").build();
        try {
            ModuleLayer.boot().configuration().resolve(ofDescriptors(sp1, sp2, app), ModuleFinder.of(), Collections.singleton("sp.app"));
            System.out.println("SPLIT:UNEXPECTED_OK");
        } catch (ResolutionException e) {
            System.out.println("SPLIT:ResolutionException");
        }
    }
}
