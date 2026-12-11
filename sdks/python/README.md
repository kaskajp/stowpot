# Stowpot Python SDK

Use Python 3.10 or later. After the PyPI release, install it with `pip install stowpot`. For a checkout preview, use `pip install /path/to/sdks/python`.

```python
import os
from stowpot import Stowpot

cms = Stowpot(base_url=os.environ["STOWPOT_URL"], token=os.environ["STOWPOT_TOKEN"])
page = cms.list_items(q="garage", limit=20)
print([item["title"] for item in page["items"]])
```

The initial SDK supports item and content type operations, pagination, item revisions, archive and restore, and idempotent item creation. Pass `next_cursor` as `cursor` on your next list call. API failures expose `status`, `code`, and `field` through `StowpotError`. Network failures propagate separately. The client accepts HTTPS and HTTP on loopback and blocks redirects.
