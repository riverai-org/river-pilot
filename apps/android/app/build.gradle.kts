import groovy.json.JsonOutput
import java.net.URI
import java.time.Duration
import javax.inject.Inject
import javax.xml.parsers.DocumentBuilderFactory
import org.gradle.api.artifacts.component.ModuleComponentIdentifier
import org.gradle.api.artifacts.result.ResolvedArtifactResult
import org.gradle.api.tasks.testing.logging.TestExceptionFormat
import org.gradle.maven.MavenModule
import org.gradle.maven.MavenPomArtifact
import org.gradle.process.ExecOperations
import org.gradle.testing.jacoco.plugins.JacocoTaskExtension
import org.gradle.testing.jacoco.tasks.JacocoReport
import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.tasks.KotlinJvmCompile

plugins {
    jacoco
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

// A release is named by its version code, as its GitHub release river-pilot-android/<version code> is.
// A build from a checkout has no release, so it says so.
val releaseVersionCode: Int? =
    providers.gradleProperty("riverPilot.android.version.code").orNull?.let { given ->
        given.toIntOrNull() ?: error("riverPilot.android.version.code is not a version code: $given")
    }

// scripts/android-release.sh sets these. Without a keystore the release variant builds unsigned,
// which is what the test job builds.
val releaseKeystore: String? = providers.environmentVariable("RIVER_PILOT_ANDROID_KEYSTORE_PATH").orNull

fun signingValue(name: String): String =
    providers.environmentVariable(name).orNull ?: error("$name is not set; scripts/android-release.sh names what a release needs")

// Use the same optional publisher pages as iOS. Independent builds need not ship either link.
fun publisherPage(setting: String, filename: String): String {
    val listing = rootProject.layout.projectDirectory.file("../../internal/app-store/metadata/en-US/$filename")
    val url = providers.environmentVariable(setting).orNull?.trim().orEmpty().ifEmpty {
        providers.fileContents(listing).asText.orNull?.trim().orEmpty()
    }
    if (url.isNotEmpty()) {
        val page = runCatching { URI(url) }.getOrNull()
        require(page?.scheme == "https" && !page.host.isNullOrEmpty() && page.userInfo == null) {
            "$setting must be an HTTPS page without credentials"
        }
    }
    return JsonOutput.toJson(url)
}

android {
    namespace = "ai.river.pilot"
    compileSdk = 37

    defaultConfig {
        applicationId = "ai.river.pilot"
        // 26 is the first release with java.time and java.util.Base64, which the kit uses.
        minSdk = 26
        targetSdk = 36
        versionCode = releaseVersionCode ?: 1
        versionName = releaseVersionCode?.toString() ?: "dev"
        buildConfigField("String", "USAGE_TOKEN", "\"\"")
        buildConfigField("String", "PRIVACY_URL", publisherPage("RIVER_PILOT_PRIVACY_URL", "privacy_url.txt"))
        buildConfigField("String", "SUPPORT_URL", publisherPage("RIVER_PILOT_SUPPORT_URL", "support_url.txt"))

        // The ABIs the app's native library is built for: 64-bit and 32-bit ARM phones, and x86_64
        // for emulators and Chromebooks. Native code a library brings for any other is left out,
        // so no phone installs an APK whose libraries it cannot load in full.
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
    }

    testOptions.unitTests.isIncludeAndroidResources = true

    buildFeatures {
        compose = true
        buildConfig = true
    }

    signingConfigs {
        if (releaseKeystore != null) {
            create("release") {
                storeFile = file(releaseKeystore)
                storePassword = signingValue("RIVER_PILOT_ANDROID_KEYSTORE_PASSWORD")
                keyAlias = signingValue("RIVER_PILOT_ANDROID_KEY_ALIAS")
                keyPassword = signingValue("RIVER_PILOT_ANDROID_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        debug {
            isPseudoLocalesEnabled = true
        }
        create("lab") {
            initWith(getByName("debug"))
            applicationIdSuffix = ".lab"
            matchingFallbacks += "debug"
        }
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
            signingConfig = signingConfigs.findByName("release")
            if (releaseKeystore != null && releaseVersionCode != null) {
                val token = providers.environmentVariable("RIVER_PILOT_MIXPANEL_TOKEN").orNull.orEmpty().trim()
                require(token.isEmpty() || token.matches(Regex("[0-9a-fA-F]{32}"))) {
                    "RIVER_PILOT_MIXPANEL_TOKEN must be empty or 32 hexadecimal digits"
                }
                buildConfigField("String", "USAGE_TOKEN", JsonOutput.toJson(token.lowercase()))
            }
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }

    lint {
        warningsAsErrors = true
        abortOnError = true
        // Dependency versions follow mobile/android's catalog; a newer release is not a defect here.
        disable += setOf("GradleDependency", "NewerVersionAvailable", "AndroidGradlePluginVersion", "OldTargetApi")
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_11)
        allWarningsAsErrors.set(true)
    }
}

composeCompiler {
    stabilityConfigurationFiles.add(layout.projectDirectory.file("compose-stability.conf"))
}

dependencies {
    implementation(project(":kit"))
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.process)
    implementation(libs.androidx.window)
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.compose.material.icons)
    // The in-app QR scanner for pairing codes: ZXing (Apache-2.0), no Play services.
    implementation(libs.zxing.android.embedded)
    // JNA, the runtime of the Kotlin binding of River Pilot's native library, with its Android libraries
    // (its AAR). It offers LGPL-2.1-or-later or Apache-2.0; it ships under Apache-2.0
    // (scripts/third-party-notices.py, MAVEN_CHOICES).
    implementation(libs.jna) { artifact { type = "aar" } }
    testImplementation(libs.junit)
    testImplementation(libs.kotlinx.coroutines.test)
    testImplementation(libs.robolectric)
    testImplementation(libs.androidx.compose.ui.test.junit4)
    debugImplementation(libs.androidx.compose.ui.test.manifest)
    "labImplementation"(libs.androidx.compose.ui.tooling)
    "labImplementation"(libs.androidx.compose.ui.tooling.preview)
}

val coverageEnabled = providers.gradleProperty("coverage").isPresent
val isCi = providers.environmentVariable("CI").isPresent

tasks.withType<Test>().configureEach {
    maxParallelForks = (Runtime.getRuntime().availableProcessors() / 2).coerceIn(1, 4)
    // Robolectric + Compose UI tests load Android SDK resources; Gradle's 512m default worker heap
    // risks GC thrashing under parallel forks.
    maxHeapSize = "2g"
    timeout.set(Duration.ofMinutes(10))
    if (name == "testLabUnitTest") {
        // The shared journey suite targets the regular application and launcher, not the Lab.
        filter.includeTestsMatching("ai.river.pilot.lab.*")
        providers.gradleProperty("lab.output").orNull?.let { directory ->
            val output = rootProject.file(directory)
            doFirst {
                require(!output.exists() || output.list()?.isEmpty() == true) {
                    "Choose an empty Lab output directory, not $output"
                }
            }
            systemProperty("lab.output", output.absolutePath)
            for (key in listOf("select", "preset", "revision")) {
                providers.gradleProperty("lab.$key").orNull?.let { systemProperty("lab.$key", it) }
            }
            outputs.upToDateWhen { false }
        }
    }
    testLogging {
        if (isCi) {
            events("started", "failed", "skipped")
        } else {
            events("failed", "skipped")
        }
        exceptionFormat = TestExceptionFormat.FULL
        showStackTraces = true
    }
    extensions.configure<JacocoTaskExtension> {
        isEnabled = coverageEnabled
        isIncludeNoLocationClasses = true
        excludes = listOf("jdk.internal.*")
    }
    val fixtures = rootProject.file("../ios/Fixtures")
    inputs.files(fixtures.resolve("relay_hosts.json"), fixtures.resolve("result_snapshot.json"))
        .withPathSensitivity(PathSensitivity.RELATIVE)
    // Relative to the test JVM's working directory, the module's folder: a test task that sets
    // another `workingDir` must pass an absolute path instead.
    systemProperty("riverPilot.fixtures", fixtures.relativeTo(projectDir).path)
}

tasks.register<JacocoReport>("jacocoDebugUnitTestReport") {
    group = "verification"
    description = "Generates JaCoCo XML and HTML coverage reports for debug unit tests (run with -Pcoverage)."
    dependsOn("testDebugUnitTest")
    executionData.setFrom(
        tasks.named<Test>("testDebugUnitTest").map { task ->
            task.extensions.getByType<JacocoTaskExtension>().destinationFile
        }
    )
    sourceDirectories.setFrom(files("src/main/kotlin"))
    val kotlinClasses = tasks.named<KotlinJvmCompile>("compileDebugKotlin").flatMap { it.destinationDirectory }
    classDirectories.setFrom(
        kotlinClasses.map { dir ->
            dir.asFileTree.matching {
                exclude("**/BuildConfig.*", "**/R.class", "**/R$*.class")
            }
        }
    )
    reports {
        xml.required.set(true)
        html.required.set(true)
    }
}

/**
 * cargo for the tasks here, as kit/build.gradle.kts has it. Android Studio on macOS starts Gradle
 * without the shell's PATH, so without the folder rustup installs cargo in: `path` is PATH with
 * that folder after the rest, and `executable` is cargo by its full path, since the JVM looks a
 * command up on its own PATH, not on the one it gives the process.
 */
object Cargo {
    // Read for each build: a Gradle daemon outlives the environment it started in.
    val path: String
        get() =
            listOfNotNull(System.getenv("PATH"), File(System.getenv("CARGO_HOME") ?: "${System.getProperty("user.home")}/.cargo", "bin").path)
                .joinToString(File.pathSeparator)

    val executable: String
        get() = path.split(File.pathSeparator).map { File(it, "cargo") }.firstOrNull { it.isFile && it.canExecute() }?.path ?: "cargo"
}

/**
 * The licenses and notices of the libraries the release APK ships, which it
 * carries as the asset THIRD-PARTY-NOTICES.txt and shows in Settings. This
 * lists each library of the release runtime classpath with its AAR and jars,
 * and the POMs of those libraries and of every parent they inherit from, and
 * scripts/third-party-notices.py --app android writes the file from them. It resolves POMs while it runs, which the
 * configuration cache does not allow.
 */
abstract class ThirdPartyNotices : DefaultTask() {
    @get:Internal
    lateinit var runtime: Configuration

    @get:Internal
    lateinit var resolver: DependencyHandler

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val script: RegularFileProperty

    /** The Cargo.toml of the Rust library the build packages, whose crates the file opens with. */
    @get:Optional
    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val rustLibrary: RegularFileProperty

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @get:Inject
    abstract val exec: ExecOperations

    init {
        notCompatibleWithConfigurationCache("resolves the libraries' POMs while it runs")
        // The classpath is not an input Gradle can compare cheaply; the file is written each time.
        outputs.upToDateWhen { false }
    }

    private fun pom(group: String, module: String, version: String): File? =
        resolver.createArtifactResolutionQuery()
            .forModule(group, module, version)
            .withArtifacts(MavenModule::class.java, MavenPomArtifact::class.java)
            .execute()
            .resolvedComponents
            .flatMap { it.getArtifacts(MavenPomArtifact::class.java) }
            .filterIsInstance<ResolvedArtifactResult>()
            .firstOrNull()
            ?.file

    /** The parent a POM names, as group:module:version, if it names one. */
    private fun parentOf(pom: File): String? {
        val parent = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(pom)
            .documentElement.getElementsByTagName("parent").item(0) ?: return null
        val nodes = parent.childNodes
        val fields = (0 until nodes.length).map { nodes.item(it) }.associate { it.nodeName to it.textContent.trim() }
        val group = fields["groupId"] ?: return null
        val module = fields["artifactId"] ?: return null
        val version = fields["version"] ?: return null
        return "$group:$module:$version"
    }

    /**
     * The POM of each of `libraries`, given as group:module:version, and of every parent they
     * inherit from, by coordinate. Each is resolved once, so a cycle of parents ends.
     */
    private fun poms(libraries: List<String>): Map<String, String> {
        val found = sortedMapOf<String, String>()
        val seen = mutableSetOf<String>()
        val queue = ArrayDeque(libraries)
        while (queue.isNotEmpty()) {
            val coordinate = queue.removeFirst()
            if (!seen.add(coordinate)) continue
            val (group, module, version) = coordinate.split(":")
            val file = pom(group, module, version) ?: continue
            found[coordinate] = file.absolutePath
            parentOf(file)?.let { queue.addLast(it) }
        }
        return found
    }

    @TaskAction
    fun write() {
        fun byLibrary(artifacts: Set<ResolvedArtifactResult>): Map<String, List<String>> =
            artifacts
                .mapNotNull { artifact -> (artifact.id.componentIdentifier as? ModuleComponentIdentifier)?.let { it to artifact.file } }
                .groupBy({ it.first.displayName }, { it.second.absolutePath })
        // Every library that puts something in the APK, as it was published: a jar or an AAR. A
        // BOM puts in nothing.
        val shipped = runtime.incoming.artifacts.artifacts
        // And the jars an AAR's code is in (classes.jar and any in libs/), where license files are
        // too: the archives the generator searches.
        val jars = byLibrary(
            runtime.incoming.artifactView {
                attributes { attribute(Attribute.of("artifactType", String::class.java), "jar") }
            }.artifacts.artifacts,
        )
        val published = byLibrary(shipped)
        val ids = shipped.mapNotNull { it.id.componentIdentifier as? ModuleComponentIdentifier }
            .distinctBy { it.displayName }
            .sortedBy { it.displayName }
        val libraries = ids.map { id ->
            mapOf(
                "group" to id.group,
                "module" to id.module,
                "version" to id.version,
                "archives" to ((published[id.displayName] ?: emptyList()) + (jars[id.displayName] ?: emptyList())).distinct(),
            )
        }
        val listing = File(temporaryDir, "libraries.json")
        val everything = mapOf("libraries" to libraries, "poms" to poms(ids.map { "${it.group}:${it.module}:${it.version}" }))
        listing.writeText(JsonOutput.prettyPrint(JsonOutput.toJson(everything)))
        val rust = rustLibrary.orNull?.asFile?.let { listOf("--rust-library", it.absolutePath) }.orEmpty()
        exec.exec {
            // The script runs cargo for the Rust library's crates.
            environment("PATH", Cargo.path)
            commandLine(
                listOf("python3", script.get().asFile.absolutePath, "--app", "android", "--libraries", listing.absolutePath) + rust +
                    output.get().file("THIRD-PARTY-NOTICES.txt").asFile.absolutePath,
            )
        }
    }
}

/**
 * River Pilot's native library, the Rust crate `crate` (river-pilot-mobile-ffi: the Iroh connection, its
 * hello and pairing), for each ABI the app ships, built with cargo-ndk. cargo-ndk aligns the
 * 64-bit libraries for 16 KB pages; scripts/check-native-libs.py checks the APK. Needs cargo with
 * the Android targets, cargo-ndk and an NDK (ANDROID_NDK_HOME); README.md says which.
 */
abstract class RustLibraries : DefaultTask() {
    @get:Input
    abstract val crate: Property<String>

    @get:Input
    abstract val abis: ListProperty<String>

    /** The lowest API level, as `minSdk`. */
    @get:Input
    abstract val platform: Property<Int>

    /** The cargo profile: `mobile-release` (fat LTO) for release builds, `release` for the rest. */
    @get:Input
    abstract val profile: Property<String>

    /** The workspace's Rust sources and manifests, its lock file and its toolchain. */
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Internal
    abstract val workspace: DirectoryProperty

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @get:Inject
    abstract val exec: ExecOperations

    @TaskAction
    fun build() {
        val out = output.get().asFile
        out.deleteRecursively()
        exec.exec {
            workingDir = workspace.get().asFile
            environment("PATH", Cargo.path)
            // The symbols go: the APK carries the library as it runs. Panics still unwind, as the
            // library's Android DNS setup needs.
            environment("CARGO_PROFILE_${profile.get().uppercase().replace('-', '_')}_STRIP", "symbols")
            commandLine(
                listOf(Cargo.executable, "ndk") + abis.get().flatMap { listOf("-t", it) } +
                    listOf("--platform", platform.get().toString(), "-o", out.absolutePath) +
                    listOf("rustc", "--locked", "--profile", profile.get(), "-p", crate.get(), "--lib", "--crate-type", "cdylib"),
            )
        }
        // Only the crate's own library: cargo-ndk also copies the shared libraries of dependencies
        // that declare a cdylib (iroh and iroh-relay do), which nothing loads.
        val library = "lib${crate.get().replace('-', '_')}.so"
        out.walk().filter { it.isFile && it.name != library }.forEach { check(it.delete()) { "could not delete $it" } }
    }
}

// The crate whose library the app packages, found by its name among the workspace's crates.
val rustWorkspace = rootProject.layout.projectDirectory.dir("../..")
val rustCrate = providers.gradleProperty("riverPilot.rustCrate").orElse("river-pilot-mobile-ffi").get()
val rustManifest: File =
    rustWorkspace.dir("crates").asFile.listFiles().orEmpty().map { it.resolve("Cargo.toml") }.firstOrNull { manifest ->
        manifest.isFile && manifest.readLines().any { it.trim() == "name = \"$rustCrate\"" }
    } ?: error("no crate named $rustCrate in the workspace")

// `-PriverPilot.rustAbis=<abi>,…` builds the library for those ABIs only: CI builds each in a job of its
// own. Every ABI the app ships, by default.
val rustAbis: List<String> =
    providers.gradleProperty("riverPilot.rustAbis").orNull?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() }
        ?: android.defaultConfig.ndk.abiFilters.sorted()

// `-PriverPilot.rustLibrariesDir=<dir>` packages libraries built already (`<dir>/<abi>/lib….so`, as
// those jobs make them) in both variants, building none.
val prebuiltRustLibraries: String? = providers.gradleProperty("riverPilot.rustLibrariesDir").orNull

/**
 * The library for one kind of build: release builds take the workspace's `mobile-release` profile
 * (fat LTO, one codegen unit: the smallest library, and the slowest to build); debug builds take
 * `release`, which builds faster.
 */
val mobileFfiCrates = listOf("mobile-ffi", "net", "phone-client", "relay-protocol", "sync")

fun rustLibrariesFor(
    name: String,
    cargoProfile: String,
) =
    tasks.register<RustLibraries>(name) {
        crate.set(rustCrate)
        abis.set(rustAbis)
        platform.set(android.defaultConfig.minSdk ?: error("minSdk is not set"))
        profile.set(cargoProfile)
        sources.from(
            rustWorkspace.files("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"),
            if (rustCrate == "river-pilot-mobile-ffi") {
                mobileFfiCrates.map { dep ->
                    rustWorkspace.dir("crates/$dep").asFileTree.matching {
                        include("**/*.rs", "**/Cargo.toml", "**/uniffi.toml")
                        exclude("**/tests/**")
                    }
                }
            } else {
                listOf(
                    rustWorkspace.dir("crates").asFileTree.matching {
                        include("**/*.rs", "**/Cargo.toml", "**/uniffi.toml")
                    }
                )
            },
        )
        workspace.set(rustWorkspace)
        output.set(layout.buildDirectory.dir("generated/rust-libraries/$cargoProfile"))
    }

val rustLibrariesRelease = rustLibrariesFor("rustLibrariesRelease", "mobile-release")

// `-PriverPilot.debugRustProfile=mobile-release` gives debug builds the release build's library, so a
// build of both makes it once.
val debugRustProfile = providers.gradleProperty("riverPilot.debugRustProfile").orElse("release").get()
val rustLibrariesDebug =
    if (debugRustProfile == "mobile-release") rustLibrariesRelease else rustLibrariesFor("rustLibrariesDebug", debugRustProfile)

val thirdPartyNotices = tasks.register<ThirdPartyNotices>("thirdPartyNotices") {
    runtime = configurations.getByName("releaseRuntimeClasspath")
    resolver = dependencies
    script.set(rootProject.layout.projectDirectory.file("../../scripts/third-party-notices.py"))
    rustLibrary.set(rustManifest)
    output.set(layout.buildDirectory.dir("generated/third-party-notices"))
}

androidComponents {
    beforeVariants(selector().withBuildType("lab")) { variant ->
        variant.hostTests.getValue(com.android.build.api.variant.HostTestBuilder.UNIT_TEST_TYPE).enable = true
    }
    // Permission-dependent platform calls are not linked into the permissionless Lab.
    onVariants { variant ->
        if (variant.buildType != "lab") {
            variant.sources.kotlin?.addStaticSourceDirectory("src/paired/kotlin")
        }
        // Every variant carries the native library, for each ABI the app ships.
        val jniLibs = variant.sources.jniLibs ?: return@onVariants
        if (prebuiltRustLibraries != null) {
            jniLibs.addStaticSourceDirectory(prebuiltRustLibraries)
        } else {
            val libraries = if (variant.buildType == "release") rustLibrariesRelease else rustLibrariesDebug
            jniLibs.addGeneratedSourceDirectory(libraries, RustLibraries::output)
        }
    }
    // Release builds carry the notices; a debug build from a checkout carries none, and says so.
    onVariants(selector().withBuildType("release")) { variant ->
        variant.sources.assets?.addGeneratedSourceDirectory(thirdPartyNotices, ThirdPartyNotices::output)
    }
}
