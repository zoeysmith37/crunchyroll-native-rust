// A stand-in for libluna-service2.so.3 for testing src/luna.rs on a computer: LSRegister refuses the Widevine
// wrapper's name (com.webos.widevine-wrapper.*), as a TV's roles may, and takes anonymous registrations.
// Build: cc -shared -fPIC -Wl,-soname,libluna-service2.so.3 -o libluna-service2.so.3 fake_luna.c
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

typedef struct LSError {
  int error_code;
  char* message;
  const char* file;
  int line;
  const char* func;
  void* padding;
  unsigned long magic;
} LSError;

static int g_refused = 0, g_anonymous = 0, g_freed = 0;

static bool refuse(const char* name, LSError* error) {
  if (name && strncmp(name, "com.webos.widevine-wrapper.", 27) == 0) {
    ++g_refused;
    if (error) {
      error->error_code = -1;
      error->message = strdup("Invalid permissions for com.webos.widevine-wrapper");
    }
    return true;
  }
  return false;
}

bool LSRegister(const char* name, void** handle, LSError* error) {
  if (refuse(name, error)) return false;
  if (!name) ++g_anonymous;
  *handle = (void*)0x1;
  return true;
}

bool LSRegisterPubPriv(const char* name, void** handle, bool public_bus, LSError* error) {
  (void)public_bus;
  return LSRegister(name, handle, error);
}

void LSErrorInit(LSError* error) {
  memset(error, 0, sizeof(*error));
  error->magic = 0x1dea;
}

void LSErrorFree(LSError* error) {
  if (error && error->message) {
    free(error->message);
    error->message = NULL;
    ++g_freed;
  }
}

int fake_luna_refused(void) { return g_refused; }
int fake_luna_anonymous(void) { return g_anonymous; }
int fake_luna_freed(void) { return g_freed; }
