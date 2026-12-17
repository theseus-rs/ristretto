//! Runtime observables detect legal but incorrectly lowered bytecode.
use super::Corpus;

fn evaluation(cases: &mut Corpus) {
    for (name, body, value) in [
        (
            "array-update",
            r#"int[] x={7,9}; int i=0; x[i++] += i++; return x[0]+":"+i;"#,
            "8:2",
        ),
        (
            "postfix-wide",
            r#"long[] x={8}; long n=x[0]++; return n+":"+x[0];"#,
            "8:9",
        ),
        (
            "array-store",
            r#"Object[] a=new String[1]; try { a[0]=1; return "bad"; } catch(ArrayStoreException e){ return "caught"; }"#,
            "caught",
        ),
        (
            "array-clone",
            r#"int[][] a={{1},{2}}; int[][] b=a.clone(); b[0][0]=7; return (a!=b)+":"+a[0][0];"#,
            "true:7",
        ),
        (
            "array-negative",
            r#"int i=0; try{ int[][] a=new int[-1][++i]; }catch(NegativeArraySizeException e){} return ""+i;"#,
            "1",
        ),
        (
            "shift-mask",
            r#"int s=65; long n=-2L; return (n>>>s)+":"+(1<<s);"#,
            "9223372036854775807:2",
        ),
        (
            "overflow",
            r#"int n=Integer.MIN_VALUE; return n/-1+":"+n%-1;"#,
            "-2147483648:0",
        ),
        (
            "infinity",
            r#"double n=-0.0; return (1/n)+":"+Double.isNaN(n/n);"#,
            "-Infinity:true",
        ),
        (
            "short-circuit",
            r#"int n=1; boolean b=(n++==1 || ++n==5) && ++n==3; return b+":"+n;"#,
            "true:3",
        ),
        (
            "conditional-null",
            r#"Integer v=null; try { int y=v==null?v:1; return ""+y; } catch(NullPointerException e){return "unboxed";}"#,
            "unboxed",
        ),
        (
            "boxed-increment",
            r#"Integer n=127; Integer before=n++; return before+":"+n;"#,
            "127:128",
        ),
        (
            "narrowing",
            r#"byte n=127; n+=2L; char c=0; c-=1; return n+":"+(int)c;"#,
            "-127:65535",
        ),
        ("concat", "String s=null; s+=1+2; return s+4+5;", "null345"),
        (
            "switch-collision",
            r#"String out=""; for(String s:new String[]{"Ea","FB","Ea!"})out+=switch(s){case "FB"->1;case "Ea"->2;default->3;};return out;"#,
            "213",
        ),
        (
            "sparse",
            r#"int k=900000; return switch(k){case -30000 -> "a";case 900000 -> "b";default -> "c";};"#,
            "b",
        ),
        (
            "dense",
            r#"int k=1; int v=0; switch(k){case 0:v++;case 1:v++;case 2:v++;case 3:v++;} return ""+v;"#,
            "3",
        ),
        (
            "labels",
            r#"int n=0; top: for(int i=0;i<3;i++){ for(int j=0;j<3;j++){ if(j==i)continue top; n++; } } return ""+n;"#,
            "3",
        ),
        (
            "finally",
            r#"String s=""; for(int i=0;i<3;i++){ try {if(i==0)continue; if(i==2)break; s+="x";}finally{s+=i;} } return s;"#,
            "0x12",
        ),
        (
            "monitor",
            r#"Object lock=new Object(); try{synchronized(lock){throw new Exception();}}catch(Exception e){return ""+Thread.holdsLock(lock);}"#,
            "false",
        ),
        (
            "multicatch",
            "try{throw new IllegalArgumentException();}catch(IllegalArgumentException | IllegalStateException e){return e.getClass().getSimpleName();}",
            "IllegalArgumentException",
        ),
        (
            "resource-order",
            "StringBuilder b=new StringBuilder(); try(AutoCloseable x=()->b.append('x'); AutoCloseable y=()->b.append('y')){ b.append('z'); } return b.toString();",
            "zyx",
        ),
        (
            "resource-suppression",
            r#"try(AutoCloseable c=()->{throw new Exception("close");}){throw new Exception("body");}catch(Exception e){return e.getMessage()+":"+e.getSuppressed()[0].getMessage();}"#,
            "body:close",
        ),
        (
            "local-class",
            r#"int n=5; class Local{int value(){return n+2;}} return ""+new Local().value();"#,
            "7",
        ),
        (
            "anonymous",
            r#"String s="oak"; Object o=new Object(){public String toString(){return s;}}; return o.toString();"#,
            "oak",
        ),
        (
            "capture",
            r#"int k=3; java.util.function.IntFunction<java.util.function.IntSupplier> f=n->()->k*n; return ""+f.apply(4).getAsInt();"#,
            "12",
        ),
        (
            "constructor-ref",
            r#"java.util.function.IntFunction<String[]> f=String[]::new; return ""+f.apply(6).getClass().getName();"#,
            "[Ljava.lang.String;",
        ),
        (
            "pattern",
            r#"Object v="ice"; return switch(v){case null -> "n";case String s when s.length()==3 -> s;default -> "d";};"#,
            "ice",
        ),
        (
            "text-block",
            "return \"\"\"\n  red\\s\n  blue\\\n  bird\n  \"\"\";",
            "red \nbluebird\n",
        ),
    ] {
        cases.observe(
            format!("execute/{name}"),
            format!("class Probe {{ static String observe() throws Exception {{ {body} }} }}"),
            value,
        );
    }
}

fn dispatch(cases: &mut Corpus) {
    for (name, source, value) in [
        (
            "bridge",
            r#"interface Codec<T>{T id(T t);} class Probe implements Codec<String>{
            public String id(String s){return s+"!";}
            static String observe(){Codec<String> c=new Probe(); return c.id("hi");}}"#,
            "hi!",
        ),
        (
            "covariant",
            r#"class Base{Object get(){return "base";}} class Probe extends Base {
            String get(){return "leaf";} static String observe(){Base b=new Probe();return b.get().toString();}}"#,
            "leaf",
        ),
        (
            "default",
            r#"interface A{default String s(){return "A";}} interface B{default String s(){return "B";}}
            class Probe implements A,B {public String s(){return B.super.s()+A.super.s();} static String observe(){return new Probe().s();}}"#,
            "BA",
        ),
        (
            "init",
            r#"class Probe { static String log=""; int i=add("i"); {add("b");} Probe(){this(1);add("c");}
            Probe(int n){add("a");} static int add(String s){log+=s;return 0;} static String observe(){new Probe();return log;}}"#,
            "ibac",
        ),
        (
            "early",
            r#"class Parent{int n; Parent(int x){n=x;}} class Probe extends Parent { Probe(int i){int x=i*2; super(x);}
            static String observe(){return ""+new Probe(7).n;}}"#,
            "14",
        ),
        (
            "nest",
            r#"class Probe {private int n=9; class Inner {int read(){return Probe.this.n;}}
            static String observe(){return ""+new Probe().new Inner().read();}}"#,
            "9",
        ),
        (
            "enum",
            r#"enum Probe { FIRST, LAST; static String observe(){Probe[] a=values();a[0]=LAST;return values()[0].name()+":"+valueOf("LAST").ordinal();}}"#,
            "FIRST:1",
        ),
        (
            "compact",
            r#"record Probe(String word){Probe{word=word.trim();} static String observe(){return ""+new Probe(" a ").equals(new Probe("a"));}}"#,
            "true",
        ),
        (
            "generic-pattern",
            r#"record Packet<T>(T value){} class Probe { static String observe(){Packet<String> p=new Packet<>(null);return switch(p){case Packet(String s)->s==null?"nil":s;};}}"#,
            "nil",
        ),
        (
            "sealed",
            "sealed interface Channel permits Probe{} final class Probe implements Channel {
            static String observe(){return Channel.class.getPermittedSubclasses()[0].getSimpleName();}}",
            "Probe",
        ),
        (
            "runtime-enum",
            r#"import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) @interface Flag{}
            enum Probe { @Flag READY; static String observe() throws Exception {return ""+Probe.class.getField("READY").isAnnotationPresent(Flag.class);}}"#,
            "true",
        ),
        (
            "type-path",
            r#"import java.lang.annotation.*; import java.lang.reflect.*; @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A{}
            class Probe {java.util.List<@A String> x; static String observe() throws Exception {
            AnnotatedParameterizedType p=(AnnotatedParameterizedType)Probe.class.getDeclaredField("x").getAnnotatedType();
            return ""+p.getAnnotatedActualTypeArguments()[0].isAnnotationPresent(A.class);}}"#,
            "true",
        ),
        (
            "record-path",
            r#"import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE) @interface A{}
            record Probe(@A String value){static String observe() throws Exception {return Probe.class.getRecordComponents()[0].getAnnotatedType().isAnnotationPresent(A.class)
                +":"+Probe.class.getDeclaredField("value").getAnnotatedType().isAnnotationPresent(A.class);}}"#,
            "true:true",
        ),
        (
            "signature",
            "class Probe<T extends Number & Runnable>{ static String observe(){return Probe.class.getTypeParameters()[0].getBounds()[1].getTypeName();}}",
            "java.lang.Runnable",
        ),
    ] {
        cases.observe(format!("dispatch/{name}"), source, value);
    }
}

pub(super) fn generate(cases: &mut Corpus) {
    evaluation(cases);
    dispatch(cases);
}

#[test]
fn programs() {
    super::verify(generate);
}
