#pragma once

/* The vendored Gumbo build expects POSIX spellings on MSVC. */
#include <string.h>
#define strcasecmp _stricmp
#define strncasecmp _strnicmp
