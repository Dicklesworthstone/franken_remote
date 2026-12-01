/* Original observation projected conservatively onto Linux CLOCK_BOOTTIME.
   The parent alone owns a writable mapping. A child maps the sealed page
   read-only before confinement; expiry/revocation is terminal in both owners. */
#ifndef FR_LINUX_OBSERVATION_H
#define FR_LINUX_OBSERVATION_H
#include <stdint.h>
typedef struct FrObservationOwner FrObservationOwner;
typedef struct FrObservationReader FrObservationReader;
int fr_observation_owner_new(FrObservationOwner **);
void fr_observation_owner_free(FrObservationOwner *);
int fr_observation_sample(uint64_t *);
/* Sample native_before BEFORE sampling the original clock/local deadline.
   Only a confirmed larger local deadline may extend a still-live projection. */
int fr_observation_publish(FrObservationOwner *, uint64_t native_before,
                           uint64_t local_at_us, uint64_t local_until_us);
void fr_observation_stop(FrObservationOwner *);
int fr_observation_duplicate(const FrObservationOwner *);
/* Open only the original spawning parent's retained descriptor, then close the
   descriptor after mapping. Neither file access nor mappings are needed later. */
int fr_observation_reader_new(uint32_t parent, uint32_t descriptor,
                              FrObservationReader **);
void fr_observation_reader_free(FrObservationReader *);
int fr_observation_check(FrObservationReader *);
/* A live poll is bounded by the original deadline AND 20ms revoke polling.
   -1 means terminal failure, never an infinite wait. */
int fr_observation_wait_ms(FrObservationReader *);
#endif
