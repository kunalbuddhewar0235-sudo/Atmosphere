package org.peanuts.atmosphere.graphics

import android.view.Surface

object NativeVulkanProbe {
    interface ContentVerificationListener {
        fun onProgress(recordIndex: Int, recordCount: Int, bytesHashed: Long, entryName: String): Boolean
    }
    // Keep the original loader failure: "not loaded" alone hides whether the APK
    // omitted the JNI library or one of its ELF dependencies failed to resolve.
    private fun describeLoadFailure(error: Throwable): String = buildString {
        append(error.javaClass.simpleName)
        error.message?.takeIf { it.isNotBlank() }?.let {
            append(": ")
            append(it)
        }
    }.take(768)

    val loadFailure: String? = try {
        System.loadLibrary("peanuts_vulkan")
        null
    } catch (error: LinkageError) {
        describeLoadFailure(error)
    } catch (error: SecurityException) {
        describeLoadFailure(error)
    }
    val isLoaded: Boolean get() = loadFailure == null
    external fun setCurrentThreadCpuAffinity(cpuMask: Long): Boolean
    external fun query(): String
    // driverDirectory must be app-private internal storage and contain libvulkan_freedreno.so.
    // hookDirectory must be ApplicationInfo.nativeLibraryDir.
    external fun queryCustomTurnip(driverDirectory: String, hookDirectory: String): String
    external fun activateCustomTurnipForShell(driverDirectory: String, hookDirectory: String, libraryName: String): String
    external fun clearCustomTurnipForShell()
    external fun handOffTitleSessionToRustShell(sessionHandle: Long)
    external fun activeTitleSessionHandle(): Long
    external fun runGuestRuntimeSmoke(): String
    external fun runGuestSvcIntegration(): String
    external fun runGuestSvcRobustness(): String
    external fun runGuestServiceIpcIntegration(): String
    external fun runGuestServiceIpcProductionRegression(): String
    external fun runGuestSchedulerBlockWake(): String
    external fun runGuestSchedulerSyncHandoff(): String
    external fun runGuestElf(image: ByteArray): String
    external fun runGuestElfLifecycle(image: ByteArray): String
    external fun runRustGuestElf(image: ByteArray): String
    external fun runRustGuestElfLifecycle(image: ByteArray): String
    external fun runRustGuestProcessRuntimeSmokeTest(): String
    external fun runGuestElfLifecycleBuiltIn(): String
    external fun runGuestElfLoaderRobustness(): String
    external fun runGuestProcessStateRobustness(): String
    external fun runGuestBufferCacheDeviceTest(): String
    external fun runGuestBufferCacheStressTest(): String
    external fun runGuestBufferCacheCapacityTest(): String
    external fun runGuestBufferCacheConcurrencyTest(): String
    external fun runGuestBufferLeaseLifetimeTest(): String
    external fun runGuestBufferDrawIntegrationTest(): String
    external fun runGuestProcessorSlotReuse(): String
    external fun runGuestMemoryFaultDiagnostics(): String
    external fun runGuestMemoryTransferAtomicity(): String
    external fun runGuestMemoryAllocationRecovery(): String
    external fun runGuestMemoryIsolation(): String
    external fun runGuestProcessMemoryIntegration(): String
    external fun runCooperativeGuestThreads(): String
    external fun runCooperativeSynchronization(): String
    external fun runA64ExclusiveMonitorTest(): String
    external fun runA64ExclusiveReservationAudit(): String
    external fun runA64BarrierAudit(): String
    external fun runA64BarrierOptionMatrixAudit(): String
    external fun getRustCoreStatus(): String
    external fun getRustShellLogs(): String
    external fun getRustShellStatus(): String
    external fun setRustShellAudioMuted(muted: Boolean)
    external fun setRustShellMemoryPoolSample(totalMemoryBytes: Long, availableMemoryBytes: Long, memoryThresholdBytes: Long, lowMemory: Boolean, lowRamDevice: Boolean)
    external fun setRustShellAppletPoolUsage(bytes: Long): Int
    external fun setRustShellPaused(paused: Boolean)
    external fun requestRustShellExit()
    private fun jsonError(stage: String, error: Throwable): String {
        val msg = describeLoadFailure(error).replace("\\", "\\\\").replace("\"", "\\\"").replace("\n", " ").replace("\r", " ")
        return "{\"ok\":false,\"stage\":\"$stage\",\"error\":\"$msg\"}"
    }
    fun guestRuntimeSmokeReport(): String = if (isLoaded) try { runGuestRuntimeSmoke() } catch (e: Exception) { jsonError("guestRuntimeJNI", e) } else "{\"ok\":false,\"stage\":\"nativeLibrary\",\"error\":\"${loadFailure.orEmpty().replace("\"", "'")}\"}"
    external fun renderTriangle(): String
    external fun runGuestBufferRendererLifecycleTest(): String
    external fun renderSurface(surface: Surface, width: Int, height: Int, seconds: Int, presentMode: Int, imageCount: Int, refreshRateHz: Int, lifecycleCycles: Int, pacingFps: Int): String
    external fun renderSurfaceLifecycleStress(surface: Surface, width: Int, height: Int, seconds: Int, presentMode: Int, imageCount: Int, refreshRateHz: Int): String
    external fun trimMemory(level: Int): String
    external fun trimAuthenticatedTitleSessionMemory(sessionHandle: Long): String
    external fun recompressAuthenticatedTitleSessionZstd(sessionHandle: Long, maximumPages: Int): String
    external fun applyAuthenticatedTitleSessionMemoryPressure(sessionHandle: Long, totalMemoryBytes: Long, availableMemoryBytes: Long, memoryThresholdBytes: Long, lowMemory: Boolean, lowRamDevice: Boolean): String
    external fun stopSurface()
    external fun surfaceStats(): String
    external fun validateResources(): String
    external fun runDeviceResourceLifetimeStressTest(): String
    external fun runConcurrentResourceLifetimeStressTest(): String
    external fun decodeMaxwellPushbuffer(): String
    external fun inspectPfs0FileDescriptor(fileDescriptor: Int): String
    external fun inspectSwitchPackageFileDescriptor(fileDescriptor: Int): String
    external fun inspectSwitchPackageFileDescriptorRust(fileDescriptor: Int): String
    external fun planGuestMemory(totalMemoryBytes: Long, availableMemoryBytes: Long, memoryThresholdBytes: Long, lowMemory: Boolean, lowRamDevice: Boolean): String
    external fun createAuthenticatedTitleSessionFromPfs0(fileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?, totalMemoryBytes: Long, availableMemoryBytes: Long, memoryThresholdBytes: Long, lowMemory: Boolean, lowRamDevice: Boolean): String
    external fun createAuthenticatedTitleSessionFromXci(fileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?, totalMemoryBytes: Long, availableMemoryBytes: Long, memoryThresholdBytes: Long, lowMemory: Boolean, lowRamDevice: Boolean): String
    external fun verifyTitleReadinessFromPfs0(fileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?): String
    external fun verifyTitleReadinessFromXci(fileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?): String
    external fun inspectVerifiedCnmtFromPfs0(fileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?): String
    external fun extractControlMetadataFromPfs0(fileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?, languagePreferences: IntArray?): android.os.Bundle?
    external fun extractControlMetadataFromXci(fileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?, languagePreferences: IntArray?): android.os.Bundle?
    external fun inspectVerifiedCnmtFromXci(fileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?): String
    external fun runAuthenticatedTitleSessionSlice(sessionHandle: Long, instructionBudget: Long): String
    external fun setAuthenticatedTitleCheatProgram(sessionHandle: Long, programWords: IntArray, enabled: Boolean): String
    external fun setAuthenticatedTitleCheatPaused(sessionHandle: Long, paused: Boolean): String
    external fun registerAuthenticatedTitleCheatMemoryRegion(sessionHandle: Long, memoryType: Int, base: Long, size: Long): String
    external fun mountAuthenticatedTitleSessionBktrUpdateFromPfs0(sessionHandle: Long, baseFileDescriptor: Int, updateFileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?, programIdOffset: Int): String
    external fun mountAuthenticatedTitleSessionBktrUpdateFromXci(sessionHandle: Long, baseFileDescriptor: Int, updateFileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?, programIdOffset: Int): String
    external fun attachAuthenticatedTitleDlcFromPfs0(sessionHandle: Long, dlcFileDescriptor: Int, prodKeys: ByteArray, titleKeys: ByteArray?): String
    external fun attachAuthenticatedTitleLayeredFsModFromDirectory(sessionHandle: Long, directoryPath: String): String
    external fun queryAuthenticatedTitleSession(sessionHandle: Long): String
    external fun openAuthenticatedTitleNvDrvDevice(sessionHandle: Long, deviceKind: Int): String
    external fun ioctlAuthenticatedTitleNvDrv(sessionHandle: Long, fd: Int, command: Int, input: ByteArray): String
    external fun closeAuthenticatedTitleNvDrvDevice(sessionHandle: Long, fd: Int): String
    external fun stopAuthenticatedTitleSession(sessionHandle: Long): String
    external fun updateAuthenticatedTitleHidKey(sessionHandle: Long, deviceId: Int, androidKeyCode: Int, pressed: Boolean): Boolean
    external fun updateAuthenticatedTitleHidAxes(sessionHandle: Long, deviceId: Int, leftX: Float, leftY: Float, rightX: Float, rightY: Float, leftTrigger: Float, rightTrigger: Float): Boolean
    external fun updateAuthenticatedTitleHidTouch(sessionHandle: Long, pointerId: Int, x: Float, y: Float, width: Int, height: Int, active: Boolean): Boolean
    external fun removeAuthenticatedTitleHidInputDevice(sessionHandle: Long, deviceId: Int): Boolean
    external fun clearAuthenticatedTitleHidTouches(sessionHandle: Long): Boolean
    // Title-scoped software GPU-VA and guest-memory mapping controls. These
    // expose the Rust mapping layer; they do not create Tegra hardware PTEs.
    external fun addAuthenticatedTitleGpuVaRegion(sessionHandle: Long, base: Long, pageSize: Int, pageCount: Long): String
    external fun reserveAuthenticatedTitleGpuVa(sessionHandle: Long, pages: Long, pageSize: Int, alignment: Long): String
    external fun freeAuthenticatedTitleGpuVa(sessionHandle: Long, gpuVa: Long, pages: Long, pageSize: Int): String
    external fun registerAuthenticatedTitleGpuMemory(sessionHandle: Long, memoryHandle: Long, guestCpuBase: Long, byteLength: Long, access: Int): String
    external fun mapAuthenticatedTitleGpuBuffer(sessionHandle: Long, memoryHandle: Long, generation: Long, bufferOffset: Long, mappingSize: Long, gpuVa: Long): String
    external fun unmapAuthenticatedTitleGpuBuffer(sessionHandle: Long, gpuVa: Long): String
    external fun unregisterAuthenticatedTitleGpuMemory(sessionHandle: Long, memoryHandle: Long, generation: Long): String
    external fun queryAuthenticatedTitleGpuBufferIdentity(sessionHandle: Long, guestGpuVa: Long, byteLength: Long): String
    external fun validateSwitchPackageFileDescriptor(fileDescriptor: Int): String
    external fun validateProdKeysFileDescriptor(fileDescriptor: Int): String
    external fun readFirstNcaEncryptedHeaderRegion(fileDescriptor: Int): String
    external fun decryptFirstNcaHeaderRegion(packageFileDescriptor: Int, prodKeysFileDescriptor: Int, verifyAllContents: Boolean, progressListener: ContentVerificationListener?): String
    external fun validateMaxwellRegisterState(): String
    external fun validateMaxwellMethodDispatch(): String
    external fun validateMappedMaxwellCommandStream(): String
    external fun validateTextureSampling(): String
    fun validateTextureSamplingReport(): String = if (isLoaded) try { validateTextureSampling() } catch (e: Exception) { jsonError("textureSamplingJNI", e) } else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
    fun validateResourcePath(): String = if (isLoaded) try { validateResources() } catch (e: Exception) { jsonError("resourceJNI", e) } else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
    fun run(): String = if (isLoaded) try { query() } catch (e: Exception) { jsonError("JNI", e) } else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
    fun render(): String = if (isLoaded) try { renderTriangle() } catch (e: Exception) { jsonError("renderJNI", e) } else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
    fun present(surface: Surface, width: Int, height: Int, seconds: Int, presentMode: Int, imageCount: Int, refreshRateHz: Int, pacingFps: Int = 0): String =
        if (isLoaded) try { renderSurface(surface, width, height, seconds, presentMode, imageCount, refreshRateHz, 0, pacingFps) }
        catch (e: Exception) { jsonError("surfaceJNI", e) }
        else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
}
