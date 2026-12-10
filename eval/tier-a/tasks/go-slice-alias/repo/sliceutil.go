// Package sliceutil provides small helpers for building slices.
package sliceutil

// Extend returns a slice with the contents of s followed by fill values, for a
// total length of n. If n is not greater than len(s), s is returned unchanged.
//
// The returned slice must be independent: later appends to the caller's s must
// not affect it, and vice versa.
func Extend(s []int, n int, fill int) []int {
	if n <= len(s) {
		return s
	}
	out := s
	for len(out) < n {
		out = append(out, fill)
	}
	return out
}
