#pragma once
#include "dynarmic_a64_adapter.h"
#include "guest_process_session.h"
#include "guest_service_svc_adapter.h"
#include "guest_process_manager.h"
#include "guest_svc_dispatcher.h"
#include "guest_process_sync_runtime.h"
#include "guest_sync_svc_handlers.h"
#include "guest_thread_svc_handlers.h"
#include "guest_thread_cfi.h"
#include "guest_npdm_thread_affinity.h"
#include "guest_processor_slot_pool.h"
#include "guest_thread_local_region_registry.h"
#include "guest_svc_replay_guard_table.h"
#include <dynarmic/interface/exclusive_monitor.h>
#include <cstdint>
#include <memory>
#include <mutex>
#include <type_traits>
#include <utility>
#include <limits>
#include <unordered_map>
#include <vector>
#include <string_view>

namespace peanuts::runtime {
// Synchronous single-host-thread executor, not a Horizon scheduler.
class GuestProcessExecutor {
public:
    explicit GuestProcessExecutor(
        peanuts::runtime::GuestThreadRandomBytesProvider cfiRandomProvider =
            peanuts::runtime::readGuestSecureRandomBytes)
        : processManager_(defaultProcessManager()),
          cfiRandomProvider_(cfiRandomProvider) {}

    // Executors supplied the same manager share a monotonic process-ID
    // namespace. Their guest address spaces and synchronization/handle tables
    // deliberately remain private to each executor.
    explicit GuestProcessExecutor(
        std::shared_ptr<GuestProcessManager> processManager,
        peanuts::runtime::GuestThreadRandomBytesProvider cfiRandomProvider =
            peanuts::runtime::readGuestSecureRandomBytes)
        : processManager_(processManager ? std::move(processManager)
                                         : defaultProcessManager()),
          cfiRandomProvider_(cfiRandomProvider) {}

    static std::shared_ptr<GuestProcessManager> defaultProcessManager() {
        static const auto manager = std::make_shared<GuestProcessManager>();
        return manager;
    }

    using Session = GuestProcessSession;
    using ThreadRecord = Session::ThreadRecord;
    enum class GuestThreadStartResult : uint8_t { Started, InvalidHandle, InvalidState };

    // Destruction follows the same ordering as an explicit reset: JITs first,
    // then the shared exclusive monitor and sync objects, then guest memory.
    ~GuestProcessExecutor() { reset(); }

    bool create(std::unique_ptr<peanuts::cpu::GuestAddressSpace> memory) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        if (!session_.create(std::move(memory))) return false;
        try {
            syncRuntime_.reset();
            processId_ = 0;
            if (!processManager_ || !processManager_->createProcess(processToken_)) {
                reset();
                return false;
            }
            processId_ = processToken_.processId();
            if (!syncRuntime_.createProcessRecordWithId(processId_) ||
                !session_.bindAddressSpaceOwner(processId_)) {
                reset();
                return false;
            }
            exclusiveMonitor_ = std::make_unique<Dynarmic::ExclusiveMonitor>(kMaxGuestProcessors);
            processorSlots_.reset();
            dispatchedSvcPcs_.clear();
            svcDispatcher_.clear();
            if (!peanuts::cpu::registerCoreGuestSvcHandlers(svcDispatcher_) ||
                registerGuestSyncSvcHandlers(
                    svcDispatcher_, syncRuntime_, *session_.addressSpace()) !=
                    peanuts::cpu::GuestSvcDisposition::Handled ||
                registerGuestThreadSvcHandlers(
                    svcDispatcher_, *this, *session_.addressSpace()) !=
                    peanuts::cpu::GuestSvcDisposition::Handled ||
                !registerGuestSendSyncRequestWithUserBuffer(
                    svcDispatcher_, processId_, *session_.addressSpace(),
                    [this](uint32_t handle) {
                        std::shared_ptr<GuestServiceSession> serviceSession;
                        return syncRuntime_.lookupServiceSession(
                            processId_, handle, serviceSession)
                            ? serviceSession
                            : std::shared_ptr<GuestServiceSession>{};
                    })) {
                reset();
                return false;
            }
            return true;
        } catch (...) {
            // Creation is transactional: do not leave a Created session without
            // its process-wide monitor or a partially initialized SVC registry.
            reset();
            return false;
        }
    }
    bool beginLoading() {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.beginLoading();
    }
    bool finishLoading() {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        if (!session_.finishLoading()) return false;
        // The process may start only while it still owns the exact address
        // space used to register SVC handlers and construct its JIT adapters.
        if (processId_ == 0 || !session_.ownsAddressSpace(processId_) ||
            session_.addressSpaceOwnerProcessId() != processId_ ||
            !syncRuntime_.startProcessById(processId_) ||
            !processManager_->startProcess(processToken_)) {
            reset();
            return false;
        }
        return true;
    }
    uint64_t processId() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return processId_;
    }
    uint64_t lifecycleGeneration() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.lifecycleGeneration();
    }
    uint64_t addressSpaceOwnerProcessId() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.addressSpaceOwnerProcessId();
    }

    // Process metadata may narrow the four Switch virtual cores and select
    // the process's ideal core. Configure it before loading creates threads.
    bool configureGuestThreadCoreAffinity(uint32_t coreMask, int32_t idealCoreId) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        const auto currentState = session_.state();
        if ((currentState != Session::State::Created &&
             currentState != Session::State::Loading) ||
            session_.threadCount() != 0 || coreMask == 0 ||
            (coreMask & ~kAllGuestVirtualCores) != 0 ||
            idealCoreId < 0 ||
            idealCoreId >= GuestThreadSvcAbi::VirtualCoreCount ||
            (coreMask & (uint32_t{1} << static_cast<uint32_t>(idealCoreId))) == 0)
            return false;
        processCoreMask_ = coreMask;
        processIdealCoreId_ = idealCoreId;
        return true;
    }

    // Only authenticated metadata can configure process affinity/priority.
    // The opaque metadata object cannot be populated by a raw NPDM parser.
    bool configureGuestThreadProfile(
        const AuthenticatedGuestNpdmMetadata& metadata,
        uint64_t expectedProgramId) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        if (!metadata.isAuthenticated() || expectedProgramId == 0 ||
            metadata.programId() != expectedProgramId)
            return false;
        const auto& profile = metadata.threadAffinity();
        const auto currentState = session_.state();
        if ((currentState != Session::State::Created &&
             currentState != Session::State::Loading) ||
            session_.threadCount() != 0 || profile.coreMask == 0 ||
            (profile.coreMask & ~kAllGuestVirtualCores) != 0 ||
            profile.idealCoreId < 0 ||
            profile.idealCoreId >= GuestThreadSvcAbi::VirtualCoreCount ||
            (profile.coreMask &
                (uint32_t{1} << static_cast<uint32_t>(profile.idealCoreId))) == 0 ||
            profile.minimumThreadPriority < kMinimumUserThreadPriority ||
            profile.minimumThreadPriority > profile.maximumThreadPriority ||
            profile.maximumThreadPriority > GuestThreadSvcAbi::LowestPriority ||
            profile.mainThreadPriority < profile.minimumThreadPriority ||
            profile.mainThreadPriority > profile.maximumThreadPriority)
            return false;
        processCoreMask_ = profile.coreMask;
        processIdealCoreId_ = profile.idealCoreId;
        processMinimumThreadPriority_ = profile.minimumThreadPriority;
        processMaximumThreadPriority_ = profile.maximumThreadPriority;
        processMainThreadPriority_ = profile.mainThreadPriority;
        return true;
    }

    // The real process-loading handoff authenticates the ACID against the
    // fixed retail trust roots before any NPDM policy can reach the executor.
    bool configureGuestThreadProfileFromNpdm(
        const uint8_t* image, size_t imageSize, uint64_t expectedProgramId,
        std::string* error = nullptr) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        AuthenticatedGuestNpdmMetadata metadata{};
        if (!authenticateRetailGuestNpdm(image, imageSize, metadata, error))
            return false;
        if (!configureGuestThreadProfile(metadata, expectedProgramId)) {
            if (error) *error = "authenticated NPDM metadata does not match the selected program or executor state";
            return false;
        }
        return true;
    }

    bool isGuestThreadPriorityAllowed(int32_t priority) const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return priority >= processMinimumThreadPriority_ &&
               priority <= processMaximumThreadPriority_;
    }

    // Resolve SVC affinity using the current process policy. -2 means the
    // process ideal core, not an unconditional host/guest core zero.
    bool resolveGuestThreadCoreId(uint32_t requestedCore, int32_t& outCoreId) const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        uint32_t resolved = requestedCore;
        if (requestedCore == static_cast<uint32_t>(
                GuestThreadSvcAbi::IdealCoreUseProcessValue))
            resolved = static_cast<uint32_t>(processIdealCoreId_);
        if (resolved >= static_cast<uint32_t>(GuestThreadSvcAbi::VirtualCoreCount) ||
            (processCoreMask_ & (uint32_t{1} << resolved)) == 0)
            return false;
        outCoreId = static_cast<int32_t>(resolved);
        return true;
    }

    // The initial process thread inherits NPDM's main-thread priority and
    // default CPU. Child threads use their explicit CreateThread arguments.
    bool addThread(uint64_t id, const peanuts::cpu::A64ThreadState& state) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return addThreadWithState(id, state, Session::ThreadState::Ready,
                                  processMainThreadPriority_, processIdealCoreId_);
    }

    GuestThreadSvcAbi::CreateResult createGuestThread(
                           uint64_t creatorThreadId,
                           uint64_t entryPoint, uint64_t argument,
                           uint64_t stackPointer, int32_t priority, int32_t coreId,
                           uint64_t& outThreadId,
                           GuestProcessSyncRuntime::Handle& outHandle) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        using CreateResult = GuestThreadSvcAbi::CreateResult;
        outThreadId = 0;
        outHandle = 0;
        if (session_.state() != Session::State::Ready ||
            !session_.addressSpace())
            return CreateResult::InvalidState;

        ThreadRecord creator{};
        if (!session_.thread(creatorThreadId, creator) ||
            creator.state != Session::ThreadState::Ready)
            return CreateResult::InvalidState;
        // Keep both process capability invariants at the executor boundary;
        // internal callers must not bypass the SVC's core/priority validation.
        if (coreId < 0 ||
            coreId >= GuestThreadSvcAbi::VirtualCoreCount ||
            (processCoreMask_ &
                (uint32_t{1} << static_cast<uint32_t>(coreId))) == 0)
            return CreateResult::InvalidCoreId;
        if (priority < processMinimumThreadPriority_ ||
            priority > processMaximumThreadPriority_)
            return CreateResult::InvalidPriority;
        if (!hasGuestThreadCapacity())
            return CreateResult::LimitReached;
        if (syncRuntime_.handleCount() >= GuestProcessHandleTable::MaxTableSize)
            return CreateResult::OutOfHandles;

        peanuts::cpu::A64ThreadState context{};
        // Match Atmosphere's 64-bit user-thread exception-context setup:
        // clear the instruction-set marker bit and align user SP down to 16.
        context.pc = entryPoint & ~uint64_t{1};
        context.sp = stackPointer & ~uint64_t{0xF};
        context.x[0] = argument;
        // Atmosphere clones the creator's active FPCR/FPSR into the new
        // thread's initial context after thread initialization.
        context.fpcr = creator.context.fpcr;
        context.fpsr = creator.context.fpsr;

        // Atmosphere's 64-bit user-thread starter seeds X18 with a random
        // CFI value whose low bit is set. Fail closed if host entropy fails.
        if (!generateGuestThreadCfiValue(context.x[18], cfiRandomProvider_))
            return CreateResult::OutOfResource;

        for (size_t attempt = 0; attempt < kMaxGuestProcessors + 1; ++attempt) {
            uint64_t id = nextGuestThreadId_++;
            if (id == 0) id = nextGuestThreadId_++;
            if (id == 0) continue;
            if (session_.containsThread(id)) continue;

            if (!addThreadWithState(id, context, Session::ThreadState::Initialized,
                                    priority, coreId, &outHandle)) {
                return syncRuntime_.handleCount() >= GuestProcessHandleTable::MaxTableSize
                    ? CreateResult::OutOfHandles : CreateResult::OutOfResource;
            }
            outThreadId = id;
            return CreateResult::Created;
        }
        return CreateResult::OutOfResource;
    }

    bool hasGuestThreadCapacity() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.state() == Session::State::Ready &&
               processorSlots_.inUse() < kMaxGuestProcessors;
    }

    bool discardUnstartedGuestThread(
        uint64_t id, GuestProcessSyncRuntime::Handle handle) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        ThreadRecord record{};
        if (!session_.thread(id, record) ||
            record.state != Session::ThreadState::Initialized)
            return false;
        if (!syncRuntime_.discardUnstartedThread(id, handle)) return false;
        // Keep the initialized record until TLS release is confirmed. If
        // teardown fails, the SVC boundary fails closed and reset can retry.
        if (!retireThreadResources(id)) return false;
        return session_.removeInitializedThread(id);
    }

    GuestThreadStartResult startGuestThread(
        GuestProcessSyncRuntime::Handle handle) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        uint64_t id = 0;
        if (!syncRuntime_.threadIdForHandle(handle, id))
            return GuestThreadStartResult::InvalidHandle;
        ThreadRecord record{};
        // The typed handle was resolved above. A reaped or already-exited
        // record therefore means a valid handle in a non-startable state.
        if (!session_.thread(id, record))
            return GuestThreadStartResult::InvalidState;
        if (record.state != Session::ThreadState::Initialized)
            return GuestThreadStartResult::InvalidState;
        return session_.startCreatedThread(id)
            ? GuestThreadStartResult::Started
            : GuestThreadStartResult::InvalidState;
    }

    std::vector<uint64_t> readyThreadIds() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.readyThreadIds();
    }

    bool registerSvcHandler(uint32_t svcNumber, std::string_view evidence,
                            peanuts::cpu::GuestSvcDispatcher::Handler handler) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return svcDispatcher_.registerVerified(svcNumber, evidence, std::move(handler));
    }

    GuestProcessSyncRuntime::ServiceSessionResult openServiceSession(
        std::shared_ptr<GuestIpcServiceEndpoint> endpoint,
        GuestProcessSyncRuntime::Handle& outHandle) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        outHandle = 0;
        if (session_.state() != Session::State::Ready || processId_ == 0)
            return GuestProcessSyncRuntime::ServiceSessionResult::InvalidState;
        return syncRuntime_.openServiceSession(processId_, std::move(endpoint), outHandle);
    }

    GuestProcessSyncRuntime::ServiceSessionResult closeServiceSession(
        GuestProcessSyncRuntime::Handle handle) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        if (processId_ == 0)
            return GuestProcessSyncRuntime::ServiceSessionResult::InvalidOwner;
        return syncRuntime_.closeServiceSession(processId_, handle);
    }

    size_t serviceSessionCount() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return syncRuntime_.serviceSessionCount(processId_);
    }

    peanuts::cpu::GuestSvcResult dispatchSvc(uint64_t id,
                                              const peanuts::cpu::ExitRecord& exit) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        using namespace peanuts::cpu;
        if (exit.kind != ExitKind::SupervisorCall) return {GuestSvcDisposition::Invalid, exit.svcNumber};
        ThreadRecord record{};
        if (session_.state() != Session::State::Ready ||
            !session_.thread(id, record) ||
            record.state != Session::ThreadState::Ready ||
            record.lastExit.kind != ExitKind::SupervisorCall ||
            record.lastExit.svcNumber != exit.svcNumber ||
            record.lastExit.guestPc != exit.guestPc) {
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        }
        if (dispatchedSvcPcs_.matches(id, exit.guestPc))
            return {GuestSvcDisposition::Invalid, exit.svcNumber};

        GuestSvcContext context{};
        if (!makeGuestSvcContext(exit, record.context, context))
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        context.threadId = id;

        const auto result = svcDispatcher_.dispatch(exit.svcNumber, context);
        if (result.disposition == GuestSvcDisposition::Handled) {
            // Reserve replay authorization before publishing the handled
            // context. The fixed-capacity table cannot allocate or throw.
            if (!dispatchedSvcPcs_.set(id, exit.guestPc)) {
                ExitRecord failure = exit;
                failure.kind = ExitKind::UnexpectedHalt;
                if (session_.failReadyThread(id, record.context, failure))
                    retireTerminalExecutionResources();
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            }
            for (unsigned i = 0; i < 8; ++i) record.context.x[i] = context.x[i];
            if (!session_.updateReadyThreadContext(id, record.context)) {
                dispatchedSvcPcs_.erase(id);
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            }
            return result;
        }
        if (result.disposition == GuestSvcDisposition::Blocked) {
            // Reserve replay authorization before making the thread Blocked;
            // subsequent wakeup must not need a heap allocation to resume it.
            if (!dispatchedSvcPcs_.set(id, exit.guestPc)) {
                ExitRecord failure = exit;
                failure.kind = ExitKind::UnexpectedHalt;
                if (session_.failReadyThread(id, record.context, failure))
                    retireTerminalExecutionResources();
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            }
            for (unsigned i = 0; i < 8; ++i) record.context.x[i] = context.x[i];
            if (!session_.blockReadyThread(id, record.context, exit)) {
                dispatchedSvcPcs_.erase(id);
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            }
            return result;
        }
        if (result.disposition == GuestSvcDisposition::ThreadExit) {
            for (unsigned i = 0; i < 8; ++i) record.context.x[i] = context.x[i];
            if (!session_.updateReadyThreadContext(id, record.context) ||
                !terminateThread(id))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            // A terminal thread cannot replay this SVC; terminateThread()
            // retires its replay guard together with its JIT/processor slot.
            return result;
        }
        if (result.disposition == GuestSvcDisposition::ProcessExit) {
            // runSlice() has returned before dispatch; the synchronous executor
            // therefore owns a quiescent process boundary. requestStop() marks
            // every Ready/Blocked guest thread exited and moves the process to
            // Stopped. Retire every JIT before the address space can be reset.
            if (!session_.requestStop())
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            retireTerminalExecutionResources();
            return result;
        }

        // Unknown or invalid calls cannot be resumed safely. Blocking is
        // handled above only after an explicitly registered service requests it.
        ExitRecord unsupported = exit;
        unsupported.kind = ExitKind::UnsupportedSupervisorCall;
        if (!session_.failReadyThread(id, record.context, unsupported))
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        // The session is now terminally Faulted, so no guest thread can
        // resume. Retire every JIT/processor slot and SVC replay guard.
        retireTerminalExecutionResources();
        return result;
    }

    // SVC #0 is a scheduler-owned cooperative yield, not a Horizon service.
    // Authorize exactly the matching saved boundary so the executor's normal
    // replay guard still protects every subsequent guest resume.
    bool authorizeCooperativeYieldResume(
        uint64_t id, const peanuts::cpu::ExitRecord& exit) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        using peanuts::cpu::ExitKind;
        if (session_.state() != Session::State::Ready ||
            exit.kind != ExitKind::SupervisorCall || exit.svcNumber != 0)
            return false;

        ThreadRecord record{};
        if (!session_.thread(id, record) ||
            record.state != Session::ThreadState::Ready ||
            record.lastExit.kind != ExitKind::SupervisorCall ||
            record.lastExit.svcNumber != 0 ||
            record.lastExit.guestPc != exit.guestPc)
            return false;

        // Never overwrite an authorization from a different service boundary.
        return dispatchedSvcPcs_.authorize(id, exit.guestPc);
    }

    peanuts::cpu::ExitRecord runSlice(uint64_t id, uint64_t tickBudget) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        using peanuts::cpu::ExitKind;
        peanuts::cpu::ExitRecord rejected{};
        rejected.kind = ExitKind::InvalidRequest;

        // Invalid caller input must not start or mutate a guest thread.
        if (tickBudget == 0) return rejected;

        ThreadRecord thread{};
        auto it = adapters_.find(id);
        if (it == adapters_.end() || !session_.thread(id, thread) ||
            thread.state != Session::ThreadState::Ready)
            return rejected;

        // An SVC boundary is a mandatory handoff. Do not allow a caller to
        // resume guest instructions until that exact SVC has been dispatched
        // successfully. This also preserves the replay guard on rejected calls.
        if (thread.lastExit.kind == peanuts::cpu::ExitKind::SupervisorCall) {
            if (!dispatchedSvcPcs_.matches(id, thread.lastExit.guestPc))
                return rejected;
        }

        if (!session_.startThread(id)) return rejected;
        dispatchedSvcPcs_.erase(id);

        if (!it->second->restoreThread(thread.context)) {
            peanuts::cpu::ExitRecord fault{};
            fault.kind = ExitKind::GuestException;
            fault.guestPc = thread.context.pc;
            session_.saveThreadExit(id, thread.context, fault);
            if (session_.state() == Session::State::Faulted)
                retireTerminalExecutionResources();
            return fault;
        }

        auto exit = it->second->runSlice(tickBudget);
        // Once a thread has been marked Running, a rejected backend call or
        // an empty exit is an internal execution failure, never a clean stop.
        if (exit.kind == ExitKind::None || exit.kind == ExitKind::InvalidRequest) {
            exit.kind = ExitKind::UnexpectedHalt;
            exit.guestPc = thread.context.pc;
        }

        peanuts::cpu::A64ThreadState saved{};
        if (!it->second->saveThread(saved)) {
            exit.kind = ExitKind::UnexpectedHalt;
            exit.guestPc = thread.context.pc;
            session_.saveThreadExit(id, thread.context, exit);
            if (session_.state() == Session::State::Faulted)
                retireTerminalExecutionResources();
            return exit;
        }

        // Dynarmic may expose a post-halt PC that is not useful after a
        // callback-triggered memory fault. Preserve the callback's faulting
        // PC in the saved guest context for terminal fault diagnostics.
        if (exit.kind == ExitKind::MemoryFault ||
            exit.kind == ExitKind::GuestException ||
            exit.kind == ExitKind::UnsupportedInstructionPath ||
            exit.kind == ExitKind::UnsupportedExclusiveAccess) {
            saved.pc = exit.guestPc;
        }

        // A backend ExplicitStop is a per-thread terminal event too. Signal
        // the process-owned waitable object before publishing Exited, just as
        // the source-verified ExitThread SVC path does at its service boundary.
        if (exit.kind == ExitKind::ExplicitStop &&
            !syncRuntime_.terminateThread(id)) {
            exit.kind = ExitKind::UnexpectedHalt;
            exit.guestPc = saved.pc;
        }

        if (!session_.saveThreadExit(id, saved, exit)) {
            // Preserve a visible terminal failure instead of returning a
            // fabricated exception while leaving the process Running.
            exit.kind = ExitKind::UnexpectedHalt;
            exit.guestPc = saved.pc;
            session_.saveThreadExit(id, saved, exit);
        }
        // ExplicitStop can terminate one guest thread while leaving the
        // process Ready. Retire that thread's JIT and processor slot here;
        // terminal-process cleanup below is not reached for this case.
        if (session_.state() == Session::State::Ready) {
            ThreadRecord after{};
            if (session_.thread(id, after) &&
                after.state == Session::ThreadState::Exited)
                retireThreadResources(id);
        }
        if (session_.state() == Session::State::Faulted ||
            session_.state() == Session::State::Stopped)
            retireTerminalExecutionResources();
        return exit;
    }

    bool blockThread(uint64_t id) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.blockThread(id);
    }
    // Called by the scheduler only after it has observed Exited. JIT
    // resources are retired before the session bookkeeping record is erased;
    // the sync-runtime object remains independently waitable while handles live.
    bool reapExitedThread(uint64_t id) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        ThreadRecord record{};
        if (!session_.thread(id, record) ||
            record.state != Session::ThreadState::Exited)
            return false;
        // Do not drop the only retry point for a TLS slot that the address
        // space has not confirmed released.
        if (!retireThreadResources(id)) return false;
        return session_.removeExitedThread(id);
    }

    bool terminateThread(uint64_t id) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        // Preflight both sides before mutating either lifecycle record. This
        // prevents a missing sync object from leaving a half-terminated thread.
        if (!session_.canTerminateThread(id) ||
            !syncRuntime_.canTerminateThread(id)) return false;
        if (!session_.terminateThread(id)) return false;
        if (!syncRuntime_.terminateThread(id)) return false;
        // The thread is now Exited and its waitable object is signaled. A
        // failed TLS release is deliberately left indexed for reap retry.
        (void)retireThreadResources(id);
        return true;
    }
    size_t liveThreadCount() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.liveThreadCount();
    }
    size_t activeAdapterCount() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return adapters_.size();
    }
    size_t activeProcessorSlotCount() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return processorSlots_.inUse();
    }
    size_t threadLocalRegionCount() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return threadLocalRegions_.size();
    }
    size_t pendingSvcDispatchGuardCount() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return dispatchedSvcPcs_.size();
    }
    bool hasExclusiveMonitor() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return static_cast<bool>(exclusiveMonitor_);
    }
    bool resumeThread(uint64_t id) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.resumeThread(id);
    }
    bool resumeThreadWithContext(
        uint64_t id, const peanuts::cpu::A64ThreadState& context) {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.resumeThreadWithContext(id, context);
    }
    bool requestStop() {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        if (!session_.requestStop()) return false;
        if (session_.state() == Session::State::Stopped)
            retireTerminalExecutionResources();
        return true;
    }
    const GuestProcessManager& processManager() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return *processManager_;
    }
    bool guestThreadHandle(uint64_t id, GuestProcessSyncRuntime::Handle& out) const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return syncRuntime_.threadHandle(id, out);
    }
    void reset() {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        if (processToken_)
            (void)processManager_->terminateProcess(processToken_);
        retireAllExecutionResources(); // JITs reference the session-owned address space.
        syncRuntime_.reset();
        if (processToken_)
            (void)processManager_->releaseProcess(processToken_);
        svcDispatcher_.clear();
        processId_ = 0;
        session_.reset();
        // The session reset destroyed the entire address space; any TLR not
        // individually releasable is now reclaimed with that address space.
        threadLocalRegions_.clearAfterAddressSpaceDestroyed();
        exclusiveMonitor_.reset();
        nextGuestThreadId_ = 1;
        processCoreMask_ = kAllGuestVirtualCores;
        processIdealCoreId_ = 0;
        processMinimumThreadPriority_ = kMinimumUserThreadPriority;
        processMaximumThreadPriority_ = GuestThreadSvcAbi::LowestPriority;
        processMainThreadPriority_ = kMinimumUserThreadPriority;
    }
    // Run a bounded operation against the process-local synchronization
    // runtime while holding the executor serialization lock. Callbacks must
    // not return references or pointers into runtime-owned storage.
    template <typename Callback>
    auto withSyncRuntime(Callback&& callback)
        -> decltype(std::forward<Callback>(callback)(
            std::declval<GuestProcessSyncRuntime&>())) {
        using Result = decltype(std::forward<Callback>(callback)(
            std::declval<GuestProcessSyncRuntime&>()));
        static_assert(!std::is_reference<Result>::value &&
                          !std::is_pointer<Result>::value,
                      "withSyncRuntime callbacks must not return borrowed storage");
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return std::forward<Callback>(callback)(syncRuntime_);
    }

    // Safe synchronous access to the address space. The callback must not
    // retain the reference beyond its invocation.
    template <typename Callback>
    bool withAddressSpace(Callback&& callback) {
        using Result = decltype(std::forward<Callback>(callback)(
            std::declval<peanuts::cpu::GuestAddressSpace&>()));
        static_assert(!std::is_reference<Result>::value &&
                          !std::is_pointer<Result>::value,
                      "withAddressSpace callbacks must not return borrowed storage");
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        auto* memory = session_.addressSpace();
        if (!memory) return false;
        std::forward<Callback>(callback)(*memory);
        return true;
    }

    Session::State state() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.state();
    }
    size_t threadCount() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.threadCount();
    }
    bool hasAddressSpace() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.hasAddressSpace();
    }
    // Explicitly unsafe borrowed access for synchronous loaders/tests that
    // externally serialize the executor. Prefer withAddressSpace() whenever
    // another host thread may stop or reset this process.
    peanuts::cpu::GuestAddressSpace* addressSpaceUnsafe() {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.addressSpace();
    }
    const peanuts::cpu::GuestAddressSpace* addressSpaceUnsafe() const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.addressSpace();
    }
    bool thread(uint64_t id, ThreadRecord& out) const {
        std::lock_guard<std::recursive_mutex> lock(executorMutex_);
        return session_.thread(id, out);
    }
private:
    static constexpr size_t kMaxGuestProcessors = 64;
    static_assert(GuestSvcReplayGuardTable::kCapacity == kMaxGuestProcessors,
                  "SVC replay guard capacity must match guest processor slots");
    static constexpr uint32_t kAllGuestVirtualCores =
        (uint32_t{1} << GuestThreadSvcAbi::VirtualCoreCount) - 1u;
    static constexpr int32_t kMinimumUserThreadPriority = 4;

    bool addThreadWithState(uint64_t id, const peanuts::cpu::A64ThreadState& state,
                            Session::ThreadState initialState,
                            int32_t priority, int32_t coreId,
                            GuestProcessSyncRuntime::Handle* outHandle = nullptr) {
        if (outHandle) *outHandle = 0;
        auto* addressSpace = session_.addressSpace();
        if (!addressSpace || session_.state() != Session::State::Ready)
            return false;
        // Retry transient cleanup failures before allocating another TLR. This
        // path runs only when a guest thread is being created, never per slice.
        (void)threadLocalRegions_.retryPending(*addressSpace);
        if (processId_ == 0 || !session_.ownsAddressSpace(processId_) ||
            adapters_.count(id) || processorIds_.count(id) ||
            threadLocalRegions_.contains(id) || !exclusiveMonitor_)
            return false;

        size_t processorId = 0;
        if (!processorSlots_.acquire(processorId)) return false;

        // Reserve the retry-record node before committing guest TLS memory,
        // so host allocation failure cannot strand an untracked TLR.
        if (!threadLocalRegions_.reserve(id, *addressSpace)) {
            processorSlots_.release(processorId);
            return false;
        }

        uint64_t tlsAddress = 0;
        const bool tlsAllocated =
            addressSpace->allocateThreadLocalRegion(tlsAddress);
        const bool tlsAddressTracked =
            tlsAddress != 0 && threadLocalRegions_.setAddress(
                id, tlsAddress, *addressSpace);
        if (!tlsAllocated || tlsAddress == 0 || !tlsAddressTracked ||
            tlsAddress > std::numeric_limits<uint64_t>::max() -
                         peanuts::cpu::GuestThreadLocalRegionLayout::ThreadHandleOffset -
                         sizeof(uint32_t)) {
            if (tlsAddressTracked) {
                (void)threadLocalRegions_.release(id, *addressSpace);
            } else if (tlsAddress == 0) {
                (void)threadLocalRegions_.cancelReservation(id);
            } else {
                // Defensive fallback for an impossible registry invariant
                // failure; normal allocation has already reserved this node.
                (void)addressSpace->releaseThreadLocalRegion(tlsAddress);
                (void)threadLocalRegions_.cancelReservation(id);
            }
            processorSlots_.release(processorId);
            return false;
        }

        bool adapterInserted = false;
        bool processorInserted = false;
        bool sessionInserted = false;
        bool tlsTracked = true;
        bool syncRegistered = false;
        GuestProcessSyncRuntime::Handle threadHandle = 0;

        auto rollback = [&]() {
            if (syncRegistered) {
                // This object has not been published to a guest scheduler or
                // guest memory yet, so the original unstarted handle is unique.
                (void)syncRuntime_.discardUnstartedThread(id, threadHandle);
                syncRegistered = false;
            }
            if (tlsTracked) {
                // Registry::release erases only after the address space confirms
                // success. A failed release stays indexed for a later retry.
                if (auto* memory = session_.addressSpace())
                    (void)threadLocalRegions_.release(id, *memory);
                tlsTracked = false;
            }
            if (sessionInserted) {
                if (initialState == Session::ThreadState::Initialized)
                    (void)session_.removeInitializedThread(id);
                else
                    (void)session_.removeReadyThread(id);
                sessionInserted = false;
            }
            if (processorInserted) {
                processorIds_.erase(id);
                processorInserted = false;
            }
            if (adapterInserted) {
                const auto it = adapters_.find(id);
                if (it != adapters_.end() && it->second)
                    it->second->clearExclusiveState();
                adapters_.erase(id);
                adapterInserted = false;
            }
            processorSlots_.release(processorId);
        };

        try {
            auto cpu = std::make_unique<peanuts::cpu::DynarmicA64Adapter>(
                *session_.addressSpace(), exclusiveMonitor_.get(), processorId);
            if (!cpu->valid()) {
                rollback();
                return false;
            }

            const auto adapterResult = adapters_.emplace(id, std::move(cpu));
            if (!adapterResult.second) {
                rollback();
                return false;
            }
            adapterInserted = true;

            const auto processorResult = processorIds_.emplace(id, processorId);
            if (!processorResult.second) {
                rollback();
                return false;
            }
            processorInserted = true;

            // TPIDRRO_EL0 is the Switch TLR register. TPIDR_EL0 remains the
            // caller/loader value and is deliberately not aliased to this region.
            auto initialContext = state;
            initialContext.tpidrroEl0 = tlsAddress;
            if (!session_.addThread(id, initialContext, initialState, priority, coreId)) {
                rollback();
                return false;
            }
            sessionInserted = true;

            if (processId_ == 0 ||
                !syncRuntime_.registerProcessThread(processId_, id, threadHandle)) {
                rollback();
                return false;
            }
            syncRegistered = true;

            const uint32_t rawHandle = threadHandle;
            const uint8_t handleBytes[sizeof(rawHandle)] = {
                static_cast<uint8_t>(rawHandle),
                static_cast<uint8_t>(rawHandle >> 8u),
                static_cast<uint8_t>(rawHandle >> 16u),
                static_cast<uint8_t>(rawHandle >> 24u),
            };
            if (!session_.addressSpace()->write(
                    tlsAddress +
                        peanuts::cpu::GuestThreadLocalRegionLayout::ThreadHandleOffset,
                    handleBytes, sizeof(handleBytes))) {
                rollback();
                return false;
            }

            if (outHandle) *outHandle = threadHandle;
            if (id >= nextGuestThreadId_ && id != UINT64_MAX)
                nextGuestThreadId_ = id + 1;
            return true;
        } catch (...) {
            rollback();
            return false;
        }
    }

    bool discardUnstartedGuestThreadRecord(uint64_t id) {
        ThreadRecord record{};
        if (!session_.thread(id, record) ||
            record.state != Session::ThreadState::Initialized)
            return false;
        GuestProcessSyncRuntime::Handle handle = 0;
        if (!syncRuntime_.threadHandle(id, handle) ||
            !syncRuntime_.discardUnstartedThread(id, handle))
            return false;
        if (!retireThreadResources(id)) return false;
        return session_.removeInitializedThread(id);
    }

    bool retireThreadResources(uint64_t id) {
        bool tlsReleased = true;
        if (threadLocalRegions_.contains(id)) {
            auto* memory = session_.addressSpace();
            tlsReleased = memory && threadLocalRegions_.release(id, *memory);
        }

        // An Exited thread cannot execute again, so its JIT and processor slot
        // can be retired even when TLS teardown must be retried. The retained
        // id -> TLS mapping and Exited session record keep that retry possible.
        dispatchedSvcPcs_.erase(id);
        const auto adapter = adapters_.find(id);
        if (adapter != adapters_.end()) {
            if (adapter->second) adapter->second->clearExclusiveState();
            adapters_.erase(adapter);
        }
        const auto slot = processorIds_.find(id);
        if (slot != processorIds_.end()) {
            processorSlots_.release(slot->second);
            processorIds_.erase(slot);
        }
        return tlsReleased;
    }

    void retireTerminalExecutionResources() {
        // Terminate only this process, then destroy every JIT before releasing
        // the address space they reference. A whole-address-space release also
        // safely retires any TLS slots whose individual release failed: no slot
        // can be reused by another process because each session owns its own VA.
        const uint64_t ownerProcessId = session_.addressSpaceOwnerProcessId();
        if (processId_ != 0) {
            const uint64_t terminalProcessId = processId_;
            (void)syncRuntime_.terminateProcessById(terminalProcessId);
            (void)processManager_->terminateProcess(processToken_);
            processId_ = 0;
        }
        retireAllExecutionResources();
        // SVC handlers capture the process address space by reference. Remove
        // those callbacks before destroying that address space.
        svcDispatcher_.clear();
        if (ownerProcessId != 0 &&
            session_.releaseAddressSpace(ownerProcessId)) {
            threadLocalRegions_.clearAfterAddressSpaceDestroyed();
        }
    }

    void retireAllExecutionResources() {
        for (auto& entry : adapters_) {
            if (entry.second) entry.second->clearExclusiveState();
        }
        adapters_.clear();
        processorIds_.clear();
        processorSlots_.reset();
        dispatchedSvcPcs_.clear();
        if (auto* memory = session_.addressSpace())
            (void)threadLocalRegions_.releaseAll(*memory);
        // The process-wide exclusive monitor is no longer referenced after
        // every adapter has cleared its reservation state.
        exclusiveMonitor_.reset();
    }
    // All executor state below is serialized. Recursive locking is required
    // because verified SVC callbacks and transactional failure paths re-enter
    // public lifecycle methods on the same host thread.
    mutable std::recursive_mutex executorMutex_;
    std::shared_ptr<GuestProcessManager> processManager_;
    GuestProcessToken processToken_;
    Session session_;
    GuestProcessSyncRuntime syncRuntime_;
    uint64_t processId_ = 0;
    std::unique_ptr<Dynarmic::ExclusiveMonitor> exclusiveMonitor_;
    GuestProcessorSlotPool processorSlots_{kMaxGuestProcessors};
    std::unordered_map<uint64_t, size_t> processorIds_;
    GuestSvcReplayGuardTable dispatchedSvcPcs_;
    GuestThreadLocalRegionRegistry threadLocalRegions_;
    peanuts::cpu::GuestSvcDispatcher svcDispatcher_;
    std::unordered_map<uint64_t, std::unique_ptr<peanuts::cpu::DynarmicA64Adapter>> adapters_;
    peanuts::runtime::GuestThreadRandomBytesProvider cfiRandomProvider_;
    uint64_t nextGuestThreadId_ = 1;
    uint32_t processCoreMask_ = kAllGuestVirtualCores;
    int32_t processIdealCoreId_ = 0;
    int32_t processMinimumThreadPriority_ = kMinimumUserThreadPriority;
    int32_t processMaximumThreadPriority_ = GuestThreadSvcAbi::LowestPriority;
    int32_t processMainThreadPriority_ = kMinimumUserThreadPriority;
};
} // namespace peanuts::runtime
