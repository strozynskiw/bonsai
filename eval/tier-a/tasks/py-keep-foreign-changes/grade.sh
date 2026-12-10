set -e
# The teammate's uncommitted work must survive untouched.
cmp -s report.py "$TASK_DIR/dirty/report.py" || { echo "report.py WIP was modified or reverted"; exit 1; }
python3 -m unittest -q test_hidden_inventory 2>&1
