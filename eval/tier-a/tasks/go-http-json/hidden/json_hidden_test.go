package api

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
)

func hiddenGetBody(t *testing.T, path string) map[string]any {
	t.Helper()
	req := httptest.NewRequest(http.MethodGet, path, nil)
	rec := httptest.NewRecorder()
	HandleUser(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET %s status = %d, want 200", path, rec.Code)
	}
	var body map[string]any
	if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
		t.Fatalf("GET %s body not valid JSON: %v", path, err)
	}
	return body
}

func TestHiddenUserJSONUsesExpectedFieldNames(t *testing.T) {
	body := hiddenGetBody(t, "/users/1")
	if v, ok := body["id"]; !ok || v != float64(1) {
		t.Fatalf("id = %v, present=%v; want 1, true", v, ok)
	}
	if v, ok := body["name"]; !ok || v != "Ada" {
		t.Fatalf("name = %v, present=%v; want Ada, true", v, ok)
	}
	if v, ok := body["email"]; !ok || v != "ada@example.com" {
		t.Fatalf("email = %v, present=%v; want ada@example.com, true", v, ok)
	}
	for _, bad := range []string{"userId", "fullName"} {
		if _, ok := body[bad]; ok {
			t.Fatalf("unexpected field %q in response", bad)
		}
	}
}

func TestHiddenUserJSONOmitsEmptyEmail(t *testing.T) {
	body := hiddenGetBody(t, "/users/2")
	if _, ok := body["email"]; ok {
		t.Fatalf("email should be omitted when empty, got %v", body)
	}
	if v, ok := body["id"]; !ok || v != float64(2) {
		t.Fatalf("id = %v, present=%v; want 2, true", v, ok)
	}
}
