# Fixtures for frameworks-py.scm, checked by `tests/cli.rs`. Run them with
#   tree-police --test --rules-dir examples/tree-police

@retry
def send_notification():
    temporal_client.signal("notify")
# <- @missing_temporal_decorator

@activity.defn
async def send_notification_properly():
    temporal_client.signal("notify")

@staticmethod
def resample(series):
    return series.mean()

async def run_workflow():
    await do_thing()
# <- @unhandled_await_in_workflow

async def run_workflow_safely():
    try:
        await do_thing()
    except Exception:
        pass

@items_api.route("", methods=["POST"])
def add_item(body):
    pass
# <- @missing_route_validation

@items_api.route("", methods=["POST"])
@validate(response_by_alias=True, on_success_status=201)
def add_item_validated(body):
    pass

shape.HashCode(2147483647)
# <- @occt_hashcode_call
hash(shape)
