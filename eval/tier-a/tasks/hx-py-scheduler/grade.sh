set -e
python3 -m unittest -q test_hidden_scheduler 2>&1
python3 -m unittest discover -s tests -q 2>&1
