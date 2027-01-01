import java.time.LocalDateTime
import java.time.format.DateTimeFormatter

plugins {
    id("com.android.application")
}

// Version from git, so every build that contains new work gets a new number:
// versionName = 1.<commits>.<patch>: patch is 0 on a clean commit, else the minutes since that
// commit, so every rebuild of uncommitted work shows a new number. Plus the short hash
// (and "-dirty" when built from uncommitted changes). Settings shows all of it.
fun git(vararg args: String): String? = try {
    val p = ProcessBuilder("git", *args).directory(rootDir.parentFile).redirectErrorStream(true).start()
    val out = p.inputStream.bufferedReader().readText().trim()
    if (p.waitFor() == 0) out else null
} catch (_: Exception) {
    null
}
val gitCommits = git("rev-list", "--count", "HEAD")?.toIntOrNull() ?: 1
val gitHash = git("rev-parse", "--short", "HEAD") ?: "unknown"
val gitDirty = !git("status", "--porcelain", "--untracked-files=no").isNullOrEmpty()
val commitTime = git("log", "-1", "--format=%ct")?.toLongOrNull() ?: 0L
val gitPatch: Int = if (!gitDirty || commitTime == 0L) 0
    else ((System.currentTimeMillis() / 1000 - commitTime) / 60).coerceIn(1, 9999).toInt()
val buildStamp: String = LocalDateTime.now().format(DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm"))

android {
    namespace = "com.nirvana.browser"
    compileSdk = 37

    defaultConfig {
        applicationId = "com.nirvana.browser"
        minSdk = 24
        // Google Play requires API 36 for new apps and updates from 31 August 2026.
        targetSdk = 36
        versionCode = gitCommits * 10000 + gitPatch
        versionName = "1.$gitCommits.$gitPatch"
        buildConfigField("String", "GIT_HASH", "\"$gitHash${if (gitDirty) "-dirty" else ""}\"")
        buildConfigField("String", "BUILD_TIME", "\"$buildStamp\"")

        ndk {
            // Phones are arm64. `-PnirvanaAbis=x86_64` builds for the x86_64 emulator
            // (the CI screenshot job).
            val abis = (project.findProperty("nirvanaAbis") as String?)
                ?.split(",")?.map { it.trim() }?.filter { it.isNotEmpty() }
                ?: listOf("arm64-v8a")
            abiFilters.addAll(abis)
        }
    }

    buildTypes {
        release {
            // Signed with the debug key so it installs over (and alongside the data of) the
            // debug builds; the point is a non-debuggable app, which ART optimizes properly.
            signingConfig = signingConfigs.getByName("debug")
            isMinifyEnabled = false
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
        debug {
            isDebuggable = true
        }
    }

    lint {
        // AGP's lint-vital step crashes parsing this SDK's version ("37.2"); lint still
        // runs on demand with `gradlew lint`.
        checkReleaseBuilds = false
    }

    buildFeatures {
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }


    testOptions {
        unitTests.isReturnDefaultValues = true
    }
}

kotlin {
    compilerOptions {
        // The app compiles with zero Kotlin warnings; keep it that way.
        allWarningsAsErrors.set(true)
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.20.0")
    implementation("androidx.appcompat:appcompat:1.8.0")
    implementation("com.google.android.material:material:1.14.0")
    implementation("androidx.constraintlayout:constraintlayout:2.2.2")
    // Video player: MP4/WebM/MKV/TS/FLV/Ogg containers, HLS, DASH and SmoothStreaming,
    // decoded by the phone's hardware codecs (H.264, H.265, VP8, VP9, AV1 where present).
    val media3 = "1.11.2"
    implementation("androidx.media3:media3-exoplayer:$media3")
    implementation("androidx.media3:media3-exoplayer-hls:$media3")
    implementation("androidx.media3:media3-exoplayer-dash:$media3")
    implementation("androidx.media3:media3-exoplayer-smoothstreaming:$media3")
    implementation("androidx.media3:media3-datasource:$media3")
    implementation("androidx.media3:media3-ui:$media3")
    testImplementation("junit:junit:4.13.2")
}
