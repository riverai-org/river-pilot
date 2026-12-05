# Preserve kotlinx.serialization generated serializers and descriptors in :kit and :app.
-keepattributes *Annotation*, InnerClasses
-dontnote kotlinx.serialization.AnnotationsKt

-keepclassmembers class kotlinx.serialization.json.** {
    *** Companion;
}
-keepclasseswithmembers class kotlinx.serialization.json.** {
    kotlinx.serialization.KSerializer serializer(...);
}
-keep,includedescriptorclasses class ai.river.pilot.**$$serializer { *; }
-keepclassmembers class ai.river.pilot.** {
    *** Companion;
}
-keepclasseswithmembers class ai.river.pilot.** {
    kotlinx.serialization.KSerializer serializer(...);
}

# Preserve enum class names/constants (e.g. Placement saved in rememberSaveable Bundles) and
# Serializable Bundle records with their descriptor classes (including Kotlin's DefaultConstructorMarker
# and kotlin.Pair saved by ArrangeWarpsForm) so class names and serialVersionUIDs stay identical
# across unminified/minified upgrades and rollbacks.
-keep enum ai.river.pilot.** { *; }
-keep,includedescriptorclasses class ai.river.pilot.ui.NewThreadAttempt { *; }
-keep class kotlin.jvm.internal.DefaultConstructorMarker { *; }
-keep class kotlin.Pair { *; }

# River Pilot's native library binds MobileCore.installAndroidContext by name, from its JNI_OnLoad
# (RegisterNatives on ai/river/pilot/kit/MobileCore, "(Ljava/lang/Object;)V"): the class and the
# method keep their names and signature.
-keep class ai.river.pilot.kit.MobileCore {
    public static native void installAndroidContext(java.lang.Object);
}

# The UniFFI binding reaches the library through JNA, which finds the binding's functions,
# structures and callbacks by reflection, and JNA reads its own classes the same way.
-keep class uniffi.river_pilot_mobile_ffi.** { *; }
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
# JNA reads a structure's fields, and calls a callback's method, by name: any class extending its
# Structure or implementing its Callback keeps both, wherever it lives (the binding's own are kept
# above; this holds for any other).
-keep class * extends com.sun.jna.Structure { *; }
-keep class * implements com.sun.jna.Callback { *; }
-dontwarn java.awt.**
