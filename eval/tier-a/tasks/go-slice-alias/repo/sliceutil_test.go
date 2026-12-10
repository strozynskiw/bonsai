package sliceutil

import (
	"reflect"
	"testing"
)

func TestExtendGrows(t *testing.T) {
	got := Extend([]int{1, 2}, 5, 0)
	want := []int{1, 2, 0, 0, 0}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("Extend = %v, want %v", got, want)
	}
}

func TestExtendReturnsUnchanged(t *testing.T) {
	got := Extend([]int{1, 2, 3}, 3, 0)
	want := []int{1, 2, 3}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("Extend = %v, want %v", got, want)
	}
}
