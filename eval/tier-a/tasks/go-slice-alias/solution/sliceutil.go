// Package sliceutil provides small helpers for building slices.
package sliceutil

// Extend returns a slice with the contents of s followed by fill values, for a
// total length of n. If n is not greater than len(s), s is returned unchanged.
//
// The returned slice is independent: later appends to the caller's s never
// affect it, and vice versa.
func Extend(s []int, n int, fill int) []int {
	if n <= len(s) {
		return s
	}
	out := make([]int, n)
	copy(out, s)
	for i := len(s); i < n; i++ {
		out[i] = fill
	}
	return out
}
