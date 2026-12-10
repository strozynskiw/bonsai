// Package api exposes an HTTP handler for the users resource.
package api

import (
	"encoding/json"
	"net/http"
	"strconv"
	"strings"
)

// User is the JSON representation returned by the users endpoint.
type User struct {
	ID    int    `json:"id"`
	Name  string `json:"name"`
	Email string `json:"email,omitempty"`
}

var users = map[int]User{
	1: {ID: 1, Name: "Ada", Email: "ada@example.com"},
	2: {ID: 2, Name: "Bob"},
}

// HandleUser writes the user identified by the trailing path segment as JSON.
func HandleUser(w http.ResponseWriter, r *http.Request) {
	id, err := strconv.Atoi(strings.TrimPrefix(r.URL.Path, "/users/"))
	if err != nil {
		http.Error(w, "not found", http.StatusNotFound)
		return
	}
	user, ok := users[id]
	if !ok {
		http.Error(w, "not found", http.StatusNotFound)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(user)
}
