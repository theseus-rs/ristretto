import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.classfile.*;
import java.lang.classfile.attribute.*;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import java.lang.invoke.MethodHandles;
import java.lang.reflect.RecordComponent;
import java.util.Arrays;
import java.util.List;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    public @interface Tag {
        String value();
        int level() default 1;
    }

    public static void main(String[] args) throws Throwable {
        ClassDesc self = ClassDesc.of("SynthRecord");
        ClassDesc cdRecord = ClassDesc.of("java.lang.Record");
        ClassDesc cdTag = ClassDesc.of("Test$Tag");

        byte[] bytes = ClassFile.of().build(self, cb -> {
            cb.withFlags(ClassFile.ACC_PUBLIC | ClassFile.ACC_FINAL | ClassFile.ACC_SUPER)
              .withSuperclass(cdRecord)
              .with(RecordAttribute.of(
                  RecordComponentInfo.of("name", ConstantDescs.CD_String),
                  RecordComponentInfo.of("score", ConstantDescs.CD_int)
              ))
              .with(RuntimeVisibleAnnotationsAttribute.of(
                  Annotation.of(cdTag,
                      AnnotationElement.ofString("value", "generated"),
                      AnnotationElement.ofInt("level", 7))
              ))
              .with(DeprecatedAttribute.of())
              .withField("name", ConstantDescs.CD_String, ClassFile.ACC_PRIVATE | ClassFile.ACC_FINAL)
              .withField("score", ConstantDescs.CD_int, ClassFile.ACC_PRIVATE | ClassFile.ACC_FINAL)
              .withMethod(ConstantDescs.INIT_NAME,
                  MethodTypeDesc.of(ConstantDescs.CD_void, ConstantDescs.CD_String, ConstantDescs.CD_int),
                  ClassFile.ACC_PUBLIC, mb -> mb
                      .with(MethodParametersAttribute.of(
                          MethodParameterInfo.ofParameter(java.util.Optional.of("name"), 0),
                          MethodParameterInfo.ofParameter(java.util.Optional.of("score"), 0)
                      ))
                      .withCode(code -> code
                          .aload(0)
                          .invokespecial(cdRecord, ConstantDescs.INIT_NAME, ConstantDescs.MTD_void)
                          .aload(0).aload(1).putfield(self, "name", ConstantDescs.CD_String)
                          .aload(0).iload(2).putfield(self, "score", ConstantDescs.CD_int)
                          .return_()))
              .withMethodBody("name", MethodTypeDesc.of(ConstantDescs.CD_String), ClassFile.ACC_PUBLIC, code ->
                  code.aload(0).getfield(self, "name", ConstantDescs.CD_String).areturn())
              .withMethodBody("score", MethodTypeDesc.of(ConstantDescs.CD_int), ClassFile.ACC_PUBLIC, code ->
                  code.aload(0).getfield(self, "score", ConstantDescs.CD_int).ireturn());
        });

        // Parse back via ClassFile API
        ClassModel cm = ClassFile.of().parse(bytes);
        RecordAttribute recAttr = cm.findAttribute(Attributes.record()).orElseThrow();
        RuntimeVisibleAnnotationsAttribute annAttr = cm.findAttribute(Attributes.runtimeVisibleAnnotations()).orElseThrow();
        boolean isDepr = cm.findAttribute(Attributes.deprecated()).isPresent();
        System.out.println("PARSE_RECORD_COMPS:" + recAttr.components().size()
                + ":" + recAttr.components().get(0).name().stringValue()
                + "," + recAttr.components().get(1).name().stringValue());
        System.out.println("PARSE_ANNS:" + annAttr.annotations().size() + ":DEPR=" + isDepr);

        MethodModel ctorModel = cm.methods().stream()
                .filter(m -> m.methodName().equalsString("<init>"))
                .findFirst().orElseThrow();
        MethodParametersAttribute mpAttr = ctorModel.findAttribute(Attributes.methodParameters()).orElseThrow();
        System.out.println("PARSE_PARAMS:"
                + mpAttr.parameters().get(0).name().orElseThrow().stringValue() + ","
                + mpAttr.parameters().get(1).name().orElseThrow().stringValue());

        System.out.println("VERIFY:" + ClassFile.of().verify(bytes).size());

        // Define and verify via Java Reflection
        Class<?> cls = MethodHandles.lookup().defineClass(bytes);
        Tag tag = cls.getAnnotation(Tag.class);
        System.out.println("REFLECT_IS_RECORD:" + cls.isRecord()
                + ":TAG=" + tag.value() + "/" + tag.level()
                + ":DEPR=" + cls.isAnnotationPresent(Deprecated.class));
        RecordComponent[] comps = cls.getRecordComponents();
        System.out.println("REFLECT_COMPS:" + Arrays.stream(comps).map(c -> c.getName() + ":" + c.getType().getSimpleName()).toList());

        Object inst = cls.getConstructor(String.class, int.class).newInstance("alpha", 99);
        System.out.println("INSTANCE:" + cls.getMethod("name").invoke(inst) + "=" + cls.getMethod("score").invoke(inst));
    }
}
