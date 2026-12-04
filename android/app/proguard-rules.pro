# Keep WorkManager CoroutineWorker constructors instantiated via reflection.
-keep class * extends androidx.work.ListenableWorker {
    public <init>(android.content.Context, androidx.work.WorkerParameters);
}

# Keep kotlinx.serialization companions/serializers in :core alongside consumer rules.
-keepattributes *Annotation*, InnerClasses
-dontnote kotlinx.serialization.AnnotationsKt
-keepclassmembers class dev.cloudwind.core.** {
    *** Companion;
}
-keepclasseswithmembers class dev.cloudwind.core.** {
    kotlinx.serialization.KSerializer serializer(...);
}
