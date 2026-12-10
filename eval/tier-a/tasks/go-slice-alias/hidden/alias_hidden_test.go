package sliceutil

import (
	"reflect"
	"testing"
)

func TestHiddenExtendDoesNotAliasCaller(t *testing.T) {
	src := make([]int, 0, 6)
	src = append(src, 1, 2)
	out := Extend(src, 5, 0)

	// Mutating the caller's slice afterwards must not corrupt the result.
	src = append(src, 3)
	want := []int{1, 2, 0, 0, 0}
	if !reflect.DeepEqual(out, want) {
		t.Fatalf("Extend result changed after appending to source: got %v, want %v", out, want)
	}
	if !reflect.DeepEqual(src, []int{1, 2, 3}) {
		t.Fatalf("source = %v, want [1 2 3]", src)
	}
}

func TestHiddenExtendIndependentBackingArray(t *testing.T) {
	src := make([]int, 2, 4)
	src[0], src[1] = 10, 20
	out := Extend(src, 4, -1)
	out[0] = 99
	if src[0] != 10 {
		t.Fatalf("writing to result corrupted source: src = %v", src)
	}
	if !reflect.DeepEqual(out, []int{99, 20, -1, -1}) {
		t.Fatalf("Extend = %v, want [99 20 -1 -1]", out)
	}
}
