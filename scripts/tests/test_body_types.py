"""What scripts/body-types.py reads from the C# sources."""

import importlib.util
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "body-types.py"
spec = importlib.util.spec_from_file_location("body_types", SCRIPT)
body_types = importlib.util.module_from_spec(spec)
spec.loader.exec_module(body_types)

PARENT = """
namespace App.Http.REST
{
    public abstract class RestResource
    {
        [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)]
        public virtual int Id { get; set; }

        [JsonIgnore]
        public virtual string ResourceName => GetType().Name;
    }
}
"""
SOURCE = """
namespace App.Api.Things
{
    public enum ThingKind { Unknown = 0, First, Last = 9 } // the kinds

    public class ThingResource : RestResource
    {
        public ThingResource()
        {
            Monitored = true;
            Kind = ThingKind.First;
        }

        public string Title { get; set; }
        public bool Monitored { get; set; }
        public int? Year { get; set; }
        public ThingKind Kind { get; set; }
        public HashSet<int> Tags { get; set; }
        public Dictionary<string, List<ThingResource>> Within { get; set; }
        public ThingPlace[] Places { get; set; }
        public long Size { get; }
        [JsonIgnore]
        public string Secret { get; set; }
    }

    public class ThingPlace
    {
        public ThingPlace(string name, int number = 1)
        {
            Name = name;
            Number = number;
        }

        public string Name { get; set; }
        public int Number { get; set; }
    }
}
"""
CONTROLLERS = """
namespace App.Api.Things
{
    public abstract class BaseController<T> : Controller
    {
        [RestPutById]
        [Consumes("application/json")]
        [Produces("application/json")]
        public ActionResult<T> Update([FromRoute] int id, [FromBody] T resource) { return Accepted("http://a/b"); }

        [HttpPost("action/{name}")]
        [Produces("application/json")]
        public ActionResult Act([FromRoute] string name, [FromBody] T resource) { return Ok(); }
    }

    public class ThingController : BaseController<ThingResource>
    {
        [HttpGet]
        [Produces("application/json")]
        public List<ThingResource> All() { return null; }

        [RestPostById]
        [Consumes("application/json")]
        public ActionResult<ThingResource> Create([FromBody] ThingResource resource) { return null; }

        [HttpPut("bulk")]
        public ActionResult Bulk([FromBody] ThingBulkResource resource) { return null; }
    }
}
"""
SETTINGS = """
namespace App.Core.Things
{
    public class LimitSettings
    {
        [FieldDefinition(0, Type = FieldType.Textbox, Label = "Ratio")]
        public double? Ratio { get; set; }
    }

    public class BaseSettings
    {
        [FieldDefinition(0, Label = "Key", HelpLink = "http://a.example/[key]")]
        public string APIKey { get; set; } // the key
    }

    public class ThingSettings : BaseSettings
    {
        [FieldDefinition(1, Label = "URL")]
        [FieldToken(TokenField.HelpText, "URL", "url", "http://[host]/x")]
        public string BaseUrl { get; set; }

        [FieldDefinition(2)]
        public LimitSettings Limits { get; set; } = new ();

        [FieldDefinition(3, Type = FieldType.Tag)]
        public IEnumerable<int> Tags { get; set; }

        [FieldDefinition(4, Type = FieldType.KeyValueList)]
        public IEnumerable<KeyValuePair<string, string>> Headers { get; set; }

        public string NotAField { get; set; }
    }
}
"""


COMMANDS = """
namespace App.Core.Messaging.Commands
{
    public abstract class Command
    {
        private bool _sends;

        public virtual bool Sends
        {
            get
            {
                return _sends;
            }

            set
            {
                _sends = value;
            }
        }

        public virtual string Message => null;
        public string Name { get; private set; }
    }

    public class CommandQueue
    {
        public int Size { get; set; }
    }

    public class RefreshThingCommand : Command
    {
        [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)]
        public int ThingId
        {
            get => 0;
            set { ThingIds.Add(value); }
        }

        public List<int> ThingIds { get; set; }
        public ThingModel Model { get; set; } = new ();

        public RefreshThingCommand()
        {
            ThingIds = new List<int>();
        }
    }

    public class ThingModel
    {
        public int Id { get; set; }
    }
}
"""


class BodyTypes(unittest.TestCase):
    def test_a_class_with_its_parent_its_enum_and_its_defaults(self):
        with tempfile.TemporaryDirectory() as folder:
            Path(folder, "RestResource.cs").write_text(PARENT)
            Path(folder, "Things.cs").write_text(SOURCE)
            sources = body_types.Sources(Path(folder))
        schemas = {"ThingResource": {"properties": {"title": {}, "monitored": {}}},
                   "ThingKind": {"enum": ["unknown", "first", "last"]}}
        writer = body_types.Writer({"components": {"schemas": schemas}}, sources)
        action = {"type": "array", "items": {"$ref": "#/components/schemas/ThingResource"}}
        self.assertEqual(writer.body(action), "[ThingResource]")
        self.assertEqual(writer.lines["ThingKind"], "enum ThingKind App.Api.Things.ThingKind unknown first last=9")
        self.assertEqual(
            writer.lines["ThingResource"],
            "type ThingResource App.Api.Things.ThingResource id:i=~ title:s monitored:b=true year:i? "
            "kind:ThingKind=first tags:<i> within:{[ThingResource]} places:(ThingPlace)")
        self.assertEqual(writer.lines["ThingPlace"], "type ThingPlace App.Api.Things.ThingPlace() name:s number:i=1")

    def test_the_type_of_a_refusal_is_on_the_action(self):
        with tempfile.TemporaryDirectory() as folder:
            Path(folder, "Controllers.cs").write_text(CONTROLLERS)
            sources = body_types.Sources(Path(folder))
        for method, path, plain in (
                ("PUT", "/thing/{id}", True), ("POST", "/thing", False),
                ("PUT", "/thing/bulk", False), ("POST", "/thing/action/{name}", True)):
            self.assertEqual(sources.plain("Thing", method, path), plain, f"{method} {path}")
        with self.assertRaises(SystemExit):
            sources.plain("Thing", "DELETE", "/thing/bulk")

    def test_the_fields_of_settings(self):
        with tempfile.TemporaryDirectory() as folder:
            Path(folder, "Settings.cs").write_text(SETTINGS)
            sources = body_types.Sources(Path(folder))
        fields = sources.fields(sources.classes["ThingSettings"][0])
        writer = body_types.Writer({"components": {"schemas": {}}}, sources)
        self.assertEqual(
            writer.fields_line("ThingSettings", fields),
            "fields ThingSettings aPIKey:s baseUrl:s limits.ratio:d? tags:[i] headers:[k]")

    def test_the_commands(self):
        with tempfile.TemporaryDirectory() as folder:
            Path(folder, "Commands.cs").write_text(COMMANDS)
            sources = body_types.Sources(Path(folder))
        writer = body_types.Writer({"components": {"schemas": {}}}, sources)
        lines = [writer.command(name, one) for name, one in sources.commands().items()]
        self.assertEqual(lines, ["command RefreshThing RefreshThingCommand"])
        self.assertEqual(
            writer.lines["RefreshThingCommand"],
            "type RefreshThingCommand App.Core.Messaging.Commands.RefreshThingCommand "
            "thingIds:[i]=[] model:ThingModel name:s=~ sends:b=~ thingId:i=~")

    def test_names_as_dotnet_writes_them(self):
        for name, written in (("Title", "title"), ("TVRageId", "tvRageId"), ("IMDb", "imDb"), ("ID", "id")):
            self.assertEqual(body_types.camel(name), written)


if __name__ == "__main__":
    unittest.main()
