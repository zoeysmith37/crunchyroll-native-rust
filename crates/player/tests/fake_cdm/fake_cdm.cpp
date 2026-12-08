// A stand-in for LG's Widevine library (libwvcdm_shared.so / libwidevine-wrapper.so) for testing cdm.rs on a
// computer: the same exports and the same C++ layout of Chromium's CDM interface 10 as LG builds it (Decrypt takes the
// stream type), with no DRM in it. It checks what the host has to get right:
// - every call into the instance comes from the thread that created it (cdm.rs runs them all on the CDM's thread);
// - callbacks may arrive on another thread (as the wrapper's luna thread delivers them) and from inside a call;
// - timers come back through TimerExpired, on the same thread;
// - Decrypt's stream type: video comes back as an "ibpi" record, audio as the clear bytes.
// Build: c++ -std=c++17 -shared -fPIC -o libfake-widevine-wrapper.so fake_cdm.cpp -lpthread
// (tools/test-fake-cdm.sh does it and runs the test.)
// With -DFAKE_LUNA it also registers on the (fake) luna bus under the wrapper's name, as LG's wrapper does, and
// refuses to make an instance when that fails: built against crates/tv/tests/fake_luna, it tests the app's fallback.

#include <atomic>
#include <cstdint>
#include <cstring>
#include <thread>

namespace cdm {

enum Status : uint32_t { kSuccess = 0, kNoKey = 2, kDecryptError = 4 };
enum StreamType : uint32_t { kStreamTypeAudio = 0, kStreamTypeVideo = 1 };

struct KeyInformation {
  const uint8_t* key_id;
  uint32_t key_id_size;
  uint32_t status;
  uint32_t system_code;
};

struct SubsampleEntry {
  uint32_t clear_bytes;
  uint32_t cipher_bytes;
};

struct InputBuffer_2 {
  const uint8_t* data;
  uint32_t data_size;
  uint32_t encryption_scheme;
  const uint8_t* key_id;
  uint32_t key_id_size;
  uint32_t pad0;
  const uint8_t* iv;
  uint32_t iv_size;
  uint32_t pad1;
  const SubsampleEntry* subsamples;
  uint32_t num_subsamples;
  uint32_t pad2;
  uint32_t crypt_byte_block;
  uint32_t skip_byte_block;
  int64_t timestamp;
};

class Buffer {
 public:
  virtual void Destroy() = 0;
  virtual uint32_t Capacity() const = 0;
  virtual uint8_t* Data() = 0;
  virtual void SetSize(uint32_t size) = 0;
  virtual uint32_t Size() const = 0;

 protected:
  virtual ~Buffer() {}
};

class DecryptedBlock {
 public:
  virtual void SetDecryptedBuffer(Buffer* buffer) = 0;
  virtual Buffer* DecryptedBuffer() = 0;
  virtual void SetTimestamp(int64_t timestamp) = 0;
  virtual int64_t Timestamp() const = 0;

 protected:
  virtual ~DecryptedBlock() {}
};

class Host_10 {
 public:
  virtual Buffer* Allocate(uint32_t capacity) = 0;
  virtual void SetTimer(int64_t delay_ms, void* context) = 0;
  virtual double GetCurrentWallTime() = 0;
  virtual void OnInitialized(bool success) = 0;
  virtual void OnResolveKeyStatusPromise(uint32_t promise_id, uint32_t key_status) = 0;
  virtual void OnResolveNewSessionPromise(uint32_t promise_id, const char* session_id, uint32_t session_id_size) = 0;
  virtual void OnResolvePromise(uint32_t promise_id) = 0;
  virtual void OnRejectPromise(uint32_t promise_id, uint32_t exception, uint32_t system_code,
                               const char* error_message, uint32_t error_message_size) = 0;
  virtual void OnSessionMessage(const char* session_id, uint32_t session_id_size, uint32_t message_type,
                                const char* message, uint32_t message_size) = 0;
  virtual void OnSessionKeysChange(const char* session_id, uint32_t session_id_size, bool has_additional_usable_key,
                                   const KeyInformation* keys_info, uint32_t keys_info_count) = 0;
  virtual void OnExpirationChange(const char* session_id, uint32_t session_id_size, double new_expiry_time) = 0;
  virtual void OnSessionClosed(const char* session_id, uint32_t session_id_size) = 0;
  virtual void SendPlatformChallenge(const char*, uint32_t, const char*, uint32_t) = 0;
  virtual void EnableOutputProtection(uint32_t desired_protection_mask) = 0;
  virtual void QueryOutputProtectionStatus() = 0;
  virtual void OnDeferredInitializationDone(uint32_t stream_type, uint32_t decoder_status) = 0;
  virtual void* CreateFileIO(void* client) = 0;
  virtual void RequestStorageId(uint32_t version) = 0;

 protected:
  virtual ~Host_10() {}
};

}  // namespace cdm

namespace {

std::atomic<int> g_violations{0};
std::atomic<int> g_timers_fired{0};
std::atomic<int> g_initialize_secure{-1};
std::atomic<int> g_module_initialized{0};
std::atomic<int> g_output_protection_answers{0};

const uint8_t kKeyId[16] = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16};

class FakeCdm {
 public:
  explicit FakeCdm(cdm::Host_10* host) : host_(host), owner_(std::this_thread::get_id()) {}

  // the slots in the order of Chromium's ContentDecryptionModule_10
  virtual void Initialize(bool, bool, bool use_hw_secure_codecs) {
    check();
    g_initialize_secure = use_hw_secure_codecs ? 1 : 0;
    // answered from another thread, a little later, like the wrapper's luna thread does
    cdm::Host_10* host = host_;
    std::thread([host]() {
      std::this_thread::sleep_for(std::chrono::milliseconds(20));
      host->OnInitialized(true);
    }).detach();
  }
  virtual void GetStatusForPolicy(uint32_t, const void*) { check(); }
  virtual void SetServerCertificate(uint32_t promise, const uint8_t*, uint32_t size) {
    check();
    if (size == 0) {
      const char message[] = "empty certificate";
      host_->OnRejectPromise(promise, 0, 1, message, sizeof(message) - 1);
      return;
    }
    // answered from inside the call, on the CDM's thread
    host_->OnResolvePromise(promise);
  }
  virtual void CreateSessionAndGenerateRequest(uint32_t promise, uint32_t, uint32_t, const uint8_t*, uint32_t) {
    check();
    host_->OnResolveNewSessionPromise(promise, "session-1", 9);
    const char challenge[] = "challenge";
    host_->OnSessionMessage("session-1", 9, 0, challenge, sizeof(challenge) - 1);
    // asks for output protection, which the host answers later through OnQueryOutputProtectionStatus
    host_->QueryOutputProtectionStatus();
  }
  virtual void LoadSession(uint32_t, uint32_t, const char*, uint32_t) { check(); }
  virtual void UpdateSession(uint32_t promise, const char* session, uint32_t session_size, const uint8_t*,
                             uint32_t) {
    check();
    if (session_size != 9 || std::memcmp(session, "session-1", 9) != 0) {
      ++g_violations;
    }
    host_->OnResolvePromise(promise);
    cdm::KeyInformation key = {kKeyId, sizeof(kKeyId), 0, 0};
    host_->OnSessionKeysChange("session-1", 9, true, &key, 1);
    // a renewal timer, as the real CDM sets one
    host_->SetTimer(10, reinterpret_cast<void*>(0x1234));
  }
  virtual void CloseSession(uint32_t promise, const char*, uint32_t) {
    check();
    host_->OnResolvePromise(promise);
  }
  virtual void RemoveSession(uint32_t, const char*, uint32_t) { check(); }
  virtual void TimerExpired(void* context) {
    check();
    if (context != reinterpret_cast<void*>(0x1234)) {
      ++g_violations;
    }
    ++g_timers_fired;
  }
  virtual cdm::Status Decrypt(const cdm::InputBuffer_2& input, cdm::DecryptedBlock* block, cdm::StreamType stream) {
    check();
    if (input.key_id_size != 16 || std::memcmp(input.key_id, kKeyId, 16) != 0) {
      return cdm::kNoKey;
    }
    if (input.iv_size != 16 || input.data == nullptr) {
      ++g_violations;
      return cdm::kDecryptError;
    }
    const uint32_t header = stream == cdm::kStreamTypeVideo ? 4 : 0;
    cdm::Buffer* buffer = host_->Allocate(input.data_size + header);
    if (!buffer || buffer->Capacity() < input.data_size + header) {
      ++g_violations;
      return cdm::kDecryptError;
    }
    if (header) {
      std::memcpy(buffer->Data(), "ibpi", 4);
    } else if (stream != cdm::kStreamTypeAudio) {
      ++g_violations;  // neither audio nor video: the stream type didn't arrive
    }
    std::memcpy(buffer->Data() + header, input.data, input.data_size);
    buffer->SetSize(input.data_size + header);
    block->SetDecryptedBuffer(buffer);
    block->SetTimestamp(input.timestamp);
    return cdm::kSuccess;
  }
  virtual uint32_t InitializeAudioDecoder(const void*) { check(); return 0; }
  virtual uint32_t InitializeVideoDecoder(const void*) { check(); return 0; }
  virtual void DeinitializeDecoder(uint32_t) { check(); }
  virtual void ResetDecoder(uint32_t) { check(); }
  virtual uint32_t DecryptAndDecodeFrame(const cdm::InputBuffer_2&, void*) { check(); return 0; }
  virtual uint32_t DecryptAndDecodeSamples(const cdm::InputBuffer_2&, void*) { check(); return 0; }
  virtual void OnPlatformChallengeResponse(const void*) { check(); }
  virtual void OnQueryOutputProtectionStatus(uint32_t result, uint32_t link_mask, uint32_t) {
    check();
    if (result == 0 && link_mask != 0) {
      ++g_output_protection_answers;
    }
  }
  virtual void OnStorageId(uint32_t, const uint8_t*, uint32_t) { check(); }
  virtual void Destroy() {
    check();
    delete this;
  }

 protected:
  virtual ~FakeCdm() {}

 private:
  void check() {
    if (std::this_thread::get_id() != owner_) {
      ++g_violations;
    }
  }

  cdm::Host_10* host_;
  std::thread::id owner_;
};

}  // namespace

extern "C" {

#ifdef FAKE_LUNA
struct LSError {
  int error_code;
  char* message;
  const char* file;
  int line;
  const char* func;
  void* padding;
  unsigned long magic;
};
bool LSRegister(const char* name, void** handle, LSError* error);
void LSErrorInit(LSError* error);
void LSErrorFree(LSError* error);
#endif

__attribute__((visibility("default"))) void InitializeCdmModule_10() { ++g_module_initialized; }

__attribute__((visibility("default"))) void DeinitializeCdmModule() {}

__attribute__((visibility("default"))) void* CreateCdmInstance(int interface_version, const char* key_system,
                                                               uint32_t key_system_size,
                                                               void* (*get_host)(int, void*), void* user_data) {
  if (interface_version != 10 || key_system_size != 18 || std::memcmp(key_system, "com.widevine.alpha", 18) != 0) {
    return nullptr;
  }
  auto* host = static_cast<cdm::Host_10*>(get_host(10, user_data));
  if (!host) {
    return nullptr;
  }
#ifdef FAKE_LUNA
  LSError error;
  LSErrorInit(&error);
  void* handle = nullptr;
  if (!LSRegister("com.webos.widevine-wrapper.12345", &handle, &error) || !handle) {
    LSErrorFree(&error);
    return nullptr;
  }
#endif
  return new FakeCdm(host);
}

__attribute__((visibility("default"))) const char* GetCdmVersion() { return "fake-17.1.1"; }

// for the test
__attribute__((visibility("default"))) int fake_cdm_violations() { return g_violations; }
__attribute__((visibility("default"))) int fake_cdm_timers_fired() { return g_timers_fired; }
__attribute__((visibility("default"))) int fake_cdm_initialize_secure() { return g_initialize_secure; }
__attribute__((visibility("default"))) int fake_cdm_module_initialized() { return g_module_initialized; }
__attribute__((visibility("default"))) int fake_cdm_output_protection_answers() { return g_output_protection_answers; }
}
