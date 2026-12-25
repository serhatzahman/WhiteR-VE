# The bridge is reached by name, through JNA.
-keep class com.sun.jna.** { *; }
-keep class com.whiterve.android.bridge.** { *; }
-keepclassmembers class * extends com.sun.jna.** { public *; }
-dontwarn java.awt.**
