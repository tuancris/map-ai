# Protocol models are (de)serialized by kotlinx.serialization; its bundled
# rules keep generated serializers. Keep the model names readable in crashes.
-keepattributes *Annotation*, InnerClasses
-keep,includedescriptorclasses class ai.mapai.mobile.data.**$$serializer { *; }
-keepclassmembers class ai.mapai.mobile.data.** {
    *** Companion;
}
