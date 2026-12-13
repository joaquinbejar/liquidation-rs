// Package liquidation provides idiomatic, zero-dependency Go bindings over CGo
// for the liquidation-ffi C11 ABI (0.1).
package liquidation

/*
#cgo pkg-config: liquidation_ffi
#include "liquidation.h"
*/
import "C"

import (
	"fmt"
	"sync"
)

const (
	// ExpectedABIMajor is the expected C ABI major version.
	ExpectedABIMajor uint32 = uint32(C.LIQ_ABI_MAJOR)
	// ExpectedABIMinor is the expected C ABI minor version.
	ExpectedABIMinor uint32 = uint32(C.LIQ_ABI_MINOR)
	// ExpectedABIPatch is the expected C ABI patch version.
	ExpectedABIPatch uint32 = uint32(C.LIQ_ABI_PATCH)
)

// ABIVersionInfo describes the linked liquidation-ffi C ABI version.
type ABIVersionInfo struct {
	Major        uint32
	Minor        uint32
	Patch        uint32
	FeatureFlags uint32
}

// ABIVersion returns the version descriptor reported by the linked liquidation-ffi library.
func ABIVersion() ABIVersionInfo {
	v := C.liq_abi_version()
	return ABIVersionInfo{
		Major:        uint32(v.major),
		Minor:        uint32(v.minor),
		Patch:        uint32(v.patch),
		FeatureFlags: uint32(v.feature_flags),
	}
}

// CrateVersion returns the liquidation-ffi crate version string.
func CrateVersion() string {
	return C.GoString(C.liq_crate_version())
}

// StatusName returns the symbolic C ABI name for a status code.
func StatusName(status int32) string {
	return C.GoString(C.liq_status_name(C.liq_status_t(status)))
}

var (
	abiOnce sync.Once
	abiErr  error
)

func validateABIVersion(expectedMajor, expectedMinor, actualMajor, actualMinor uint32) error {
	if expectedMajor == 0 {
		if actualMajor != 0 || actualMinor != expectedMinor {
			return fmt.Errorf("%w: expected %d.%d, got %d.%d",
				ErrABIMismatch, expectedMajor, expectedMinor, actualMajor, actualMinor)
		}
		return nil
	}
	if actualMajor != expectedMajor || actualMinor < expectedMinor {
		return fmt.Errorf("%w: expected %d.%d+, got %d.%d",
			ErrABIMismatch, expectedMajor, expectedMinor, actualMajor, actualMinor)
	}
	return nil
}

func checkABIVersion() error {
	abiOnce.Do(func() {
		v := C.liq_abi_version()
		abiErr = validateABIVersion(ExpectedABIMajor, ExpectedABIMinor, uint32(v.major), uint32(v.minor))
	})
	return abiErr
}
